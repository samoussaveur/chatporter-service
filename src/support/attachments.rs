mod codec;

use super::*;
use axum::{
    Extension,
    body::Bytes,
    extract::{DefaultBodyLimit, Request},
    middleware::{Next, from_fn_with_state},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::sync::Semaphore;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENCODED_BYTES: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
pub(super) const MAX_ATTACHMENTS: usize = 3;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/support/attachments/stage",
            post(stage)
                .layer(DefaultBodyLimit::max(MAX_ENCODED_BYTES + 1024))
                .layer(from_fn_with_state(
                    Arc::new(Semaphore::new(2)),
                    admit_upload,
                )),
        )
        .route(
            "/api/support/tickets/{ticket_id}/attachments/{id}",
            get(download),
        )
        .route("/api/support/guest/attachment", post(guest_download))
        .route(
            "/api/support/tickets/{ticket_id}/attachments/{id}/remove",
            post(remove),
        )
}

pub(super) fn start_cleanup(db: PgPool) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15 * 60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let result = sqlx::query(
                "DELETE FROM cp_support_attachments
                 WHERE ticket_id IS NULL AND expires_at <= now()",
            )
            .execute(&db)
            .await;
            if result.is_err() {
                eprintln!("Nettoyage temporaire des images Support indisponible.");
            }
        }
    });
}

#[derive(Deserialize)]
struct StageInput {
    id: Uuid,
    staging_key: Uuid,
    image: String,
}

fn valid_key(value: Uuid) -> bool {
    value.get_version_num() == 4 && value.get_variant() == uuid::Variant::RFC4122
}

fn hash(value: &[u8]) -> Vec<u8> {
    Sha256::digest(value).to_vec()
}

async fn lock_batch(tx: &mut Transaction<'_, Postgres>, key: Uuid) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 20261208))")
        .bind(key.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct StoredImage {
    staging_key_hash: Option<Vec<u8>>,
    staged_owner: Option<String>,
    source_hash: Option<Vec<u8>>,
    expired: bool,
}

impl StoredImage {
    fn verify(
        &self,
        key_hash: &[u8],
        owner: Option<&str>,
        source_hash: &[u8],
    ) -> Result<(), Error> {
        if self.staging_key_hash.as_deref() == Some(key_hash)
            && self.staged_owner.as_deref() == owner
            && self.source_hash.as_deref() == Some(source_hash)
        {
            return Ok(());
        }
        Err(conflict(
            "Cet identifiant d’image est déjà utilisé. Sélectionnez à nouveau l’image.",
        ))
    }
}

const GET_STAGED: &str = "SELECT staging_key_hash,staged_owner,source_hash,
    COALESCE(expires_at <= now(), false) AS expired
    FROM cp_support_attachments WHERE id=$1";

async fn admit_upload(
    State(slots): State<Arc<Semaphore>>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, Error> {
    if request.method() != axum::http::Method::POST {
        return Ok(next.run(request).await);
    }
    let _slot = slots.try_acquire().map_err(|_| {
        Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Le traitement des images est occupé. Réessayez.".into(),
        )
    })?;
    limits.check_upload(peer.ip())?;
    tokio::time::timeout(Duration::from_secs(60), next.run(request))
        .await
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "L’envoi de l’image a pris trop de temps. Réessayez.".into(),
            )
        })
}

async fn stage(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<StageInput>,
) -> Result<Json<Value>, Error> {
    if !valid_key(input.id) || !valid_key(input.staging_key) {
        return Err(bad(
            "L’identifiant ou la clé temporaire de l’image est invalide.",
        ));
    }
    let actor = if headers.contains_key("authorization") {
        Some(connected(&app, &headers).await?)
    } else {
        None
    };
    let owner = actor.as_ref().and_then(SupportActor::id);
    if input.image.len() > MAX_ENCODED_BYTES {
        return Err(bad("Les images sont limitées à 8 Mio chacune."));
    }
    let data = STANDARD
        .decode(&input.image)
        .map_err(|_| bad("Le fichier envoyé ne correspond pas à une image préparée."))?;
    if data.is_empty() || data.len() > MAX_IMAGE_BYTES {
        return Err(bad("Les images sont limitées à 8 Mio chacune."));
    }
    let source_hash = hash(&data);
    let key_hash = hash(input.staging_key.as_bytes());
    if let Some(previous) = sqlx::query_as::<_, StoredImage>(GET_STAGED)
        .bind(input.id)
        .fetch_optional(&app.db)
        .await?
    {
        previous.verify(&key_hash, owner, &source_hash)?;
        if !previous.expired {
            return Ok(Json(json!({"id":input.id})));
        }
    }
    let image = codec::sanitize(&data).await?;

    let mut tx = app.db.begin().await?;
    lock_batch(&mut tx, input.staging_key).await?;
    let previous = sqlx::query_as::<_, StoredImage>(&format!("{GET_STAGED} FOR UPDATE"))
        .bind(input.id)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(previous) = previous {
        previous.verify(&key_hash, owner, &source_hash)?;
        if previous.expired {
            sqlx::query("UPDATE cp_support_attachments SET expires_at=now()+interval '24 hours' WHERE id=$1")
                .bind(input.id).execute(&mut *tx).await?;
        }
    } else {
        // Serialize quota reservations across upload batches and service processes.
        sqlx::query("SELECT pg_advisory_xact_lock(20261208, 11)")
            .execute(&mut *tx)
            .await?;
        let (staged_count, staged_bytes): (i64, i64) = sqlx::query_as(
            "SELECT count(*), COALESCE(sum(octet_length(png)),0)
             FROM cp_support_attachments WHERE ticket_id IS NULL",
        )
        .fetch_one(&mut *tx)
        .await?;
        if staged_count >= 512 || staged_bytes + image.data.len() as i64 > 256 * 1024 * 1024 {
            return Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Le stockage temporaire des images est occupé. Réessayez ou envoyez le ticket sans image.".into(),
            ));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM cp_support_attachments
             WHERE staging_key_hash=$1 AND ticket_id IS NULL AND expires_at > now()",
        )
        .bind(&key_hash)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_ATTACHMENTS as i64 {
            return Err(bad("Ajoutez au maximum trois images au signalement."));
        }
        let inserted = sqlx::query(
            "INSERT INTO cp_support_attachments(id,staging_key_hash,staged_owner,source_hash,png,width,height,expires_at)
             VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '24 hours')
             ON CONFLICT(id) DO NOTHING",
        )
            .bind(input.id).bind(key_hash).bind(owner).bind(source_hash)
            .bind(image.data).bind(image.width).bind(image.height)
            .execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(conflict(
                "Cet identifiant d’image est déjà utilisé. Sélectionnez à nouveau l’image.",
            ));
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"id":input.id})))
}

pub(super) async fn attach(
    tx: &mut Transaction<'_, Postgres>,
    ticket_id: Uuid,
    actor: &SupportActor,
    ids: &[Uuid],
    key: Option<Uuid>,
) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    if ids.len() > MAX_ATTACHMENTS || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
        return Err(bad(
            "Ajoutez au maximum trois images différentes au signalement.",
        ));
    }
    let key = key
        .filter(|value| valid_key(*value))
        .ok_or_else(|| bad("La clé temporaire des images est invalide."))?;
    lock_batch(tx, key).await?;
    let linked = sqlx::query(
        "UPDATE cp_support_attachments
         SET ticket_id=$2,position=array_position($1,id),expires_at=NULL
         WHERE id=ANY($1) AND ticket_id IS NULL AND expires_at > now()
           AND staging_key_hash=$3 AND staged_owner IS NOT DISTINCT FROM $4",
    )
    .bind(ids)
    .bind(ticket_id)
    .bind(hash(key.as_bytes()))
    .bind(actor.id())
    .execute(&mut **tx)
    .await?;
    if linked.rows_affected() != ids.len() as u64 {
        return Err(Error(StatusCode::UNPROCESSABLE_ENTITY, "Une image temporaire a expiré ou n’est plus disponible. Rechargez les images avant de réessayer.".into()));
    }
    Ok(())
}

async fn download(
    State(app): State<App>,
    headers: HeaderMap,
    Path((ticket_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Error> {
    let actor = connected(&app, &headers).await?;
    image_response(&app.db, &actor, ticket_id, id).await
}

#[derive(Deserialize)]
struct GuestDownload {
    #[serde(flatten)]
    credentials: tickets::GuestCredentials,
    id: Uuid,
}

async fn guest_download(
    State(app): State<App>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<GuestDownload>,
) -> Result<Response, Error> {
    let (actor, ticket_id) = tickets::guest_access(&app, &limits, peer, input.credentials).await?;
    image_response(&app.db, &actor, ticket_id, input.id).await
}

async fn image_response(
    db: &PgPool,
    actor: &SupportActor,
    ticket_id: Uuid,
    id: Uuid,
) -> Result<Response, Error> {
    let data: Vec<u8> = sqlx::query_scalar(
        "SELECT a.png FROM cp_support_attachments a JOIN cp_support_tickets t ON t.id=a.ticket_id
         WHERE t.id=$1 AND a.id=$2 AND a.png IS NOT NULL AND ($3 OR t.owner=$4 OR t.guest_hash=$5)",
    )
    .bind(ticket_id)
    .bind(id)
    .bind(actor.admin)
    .bind(actor.id())
    .bind(&actor.guest_hash)
    .fetch_optional(db)
    .await?
    .ok_or_else(not_found)?;
    Ok((
        [
            ("content-type", "image/png"),
            ("x-content-type-options", "nosniff"),
            ("content-disposition", "inline"),
        ],
        Bytes::from(data),
    )
        .into_response())
}

async fn remove(
    State(app): State<App>,
    headers: HeaderMap,
    Path((ticket_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, Error> {
    let actor = administrator(&app, &headers).await?;
    let mut tx = app.db.begin().await?;
    let ticket = tickets::locked(&mut tx, &actor, ticket_id).await?;
    let removed: Option<bool> = sqlx::query_scalar(
        "SELECT removed_at IS NOT NULL FROM cp_support_attachments WHERE ticket_id=$1 AND id=$2 FOR UPDATE",
    ).bind(ticket_id).bind(id).fetch_optional(&mut *tx).await?;
    if let Some(false) = removed {
        sqlx::query(
            "UPDATE cp_support_attachments SET removed_at=now(),png=NULL,
             source_hash=NULL,staged_owner=NULL,staging_key_hash=NULL WHERE id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tickets::history(
            &mut tx,
            &actor,
            ticket_id,
            "remove_attachment",
            Some(&id.to_string()),
            true,
        )
        .await?;
        tickets::save(&mut tx, &ticket).await?;
    } else if removed.is_none() {
        return Err(not_found());
    }
    tx.commit().await?;
    Ok(Json(json!({"removed":true})))
}
