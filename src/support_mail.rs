use super::*;
use axum::{Extension, extract::ConnectInfo};
use std::{net::SocketAddr, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};

struct Mailer {
    from: String,
    executable: String,
}

impl Mailer {
    fn configured() -> Option<Self> {
        let from = env::var("CHATPORTER_SUPPORT_MAIL_FROM").ok()?;
        if !valid_address(&from) {
            return None;
        }
        let executable = env::var("CHATPORTER_SUPPORT_SENDMAIL_PATH")
            .unwrap_or_else(|_| "/usr/sbin/sendmail".into());
        if !std::path::Path::new(&executable).is_absolute() {
            return None;
        }
        Some(Self { from, executable })
    }

    async fn deliver(&self, recipient: &str, body: &str) -> std::io::Result<()> {
        if !valid_address(recipient) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let message = format!(
            "From: {}\nTo: {recipient}\nSubject: ChatPorter - Support\nMIME-Version: 1.0\nContent-Type: text/plain; charset=UTF-8\n\n{body}\n",
            self.from
        );
        let mut child = Command::new(&self.executable)
            .args(["-i", "-t"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
        input.write_all(message.as_bytes()).await?;
        drop(input);
        if child.wait().await?.success() {
            Ok(())
        } else {
            Err(std::io::Error::other("Transfert e-mail indisponible"))
        }
    }
}

pub(super) fn valid_address(address: &str) -> bool {
    if address.len() > 254 {
        return false;
    }
    let Some((name, domain)) = address.split_once('@') else {
        return false;
    };
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && domain.contains('.')
        && domain.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[derive(Deserialize)]
struct Verification {
    reference: String,
    code: Uuid,
    verification_code: Option<Uuid>,
}

async fn credential(db: &PgPool, input: &Verification) -> Result<(Uuid, String), Error> {
    let digest = Sha256::digest(input.code.as_bytes()).to_vec();
    sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id, email FROM cp_support_tickets
         WHERE reference = $1 AND guest_hash = $2 AND email IS NOT NULL",
    )
    .bind(input.reference.trim().to_ascii_uppercase())
    .bind(digest)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| {
        Error(
            StatusCode::NOT_FOUND,
            "Suivi de ticket indisponible.".into(),
        )
    })
}

fn mail_unavailable() -> Error {
    Error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Les notifications e-mail sont indisponibles. Vous pouvez suivre le ticket avec votre code privé.".into(),
    )
}

async fn request_verification(
    State(app): State<App>,
    Extension(limits): Extension<support::GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<Verification>,
) -> Result<Json<Value>, Error> {
    limits.check(peer.ip(), false)?;
    let (id, address) = credential(&app.db, &input).await?;
    if !enabled() {
        return Err(mail_unavailable());
    }
    if !valid_address(&address) {
        return Err(bad("Format d’adresse e-mail non pris en charge."));
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(lower($1), 1439))")
        .bind(&address)
        .execute(&mut *tx)
        .await?;
    let (verified, recent) = sqlx::query_as::<_, (bool, bool)>(
        "SELECT verified_at IS NOT NULL, requested_at > now() - interval '1 minute'
         FROM cp_support_email_verification WHERE ticket_id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_default();
    if verified {
        return Ok(Json(json!({"verified":true})));
    }
    let sent_recently: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM cp_support_mail_queue
         WHERE lower(recipient) = lower($1) AND kind = 'verify' AND created_at >= now() - interval '1 hour'",
    )
    .bind(&address)
    .fetch_one(&mut *tx)
    .await?;
    if recent || sent_recently >= 5 {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "Un code a déjà été demandé récemment. Attendez avant de réessayer.".into(),
        ));
    }
    let code = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO cp_support_email_verification (ticket_id,address,code_hash,expires_at)
         VALUES ($1,$2,$3,now() + interval '15 minutes')
         ON CONFLICT (ticket_id) DO UPDATE SET code_hash = EXCLUDED.code_hash,
         address = EXCLUDED.address, expires_at = EXCLUDED.expires_at, requested_at = now(), attempts = 0",
    )
    .bind(id)
    .bind(&address)
    .bind(Sha256::digest(code.as_bytes()).to_vec())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE cp_support_mail_queue SET delivered_at=now(),verification_code=NULL
         WHERE ticket_id=$1 AND kind='verify' AND delivered_at IS NULL AND failed_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO cp_support_mail_queue (ticket_id,kind,recipient,verification_code)
         VALUES ($1,'verify',$2,$3)",
    )
    .bind(id)
    .bind(address)
    .bind(code.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"queued":true})))
}

async fn verify(
    State(app): State<App>,
    Extension(limits): Extension<support::GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<Verification>,
) -> Result<Json<Value>, Error> {
    limits.check(peer.ip(), false)?;
    let (id, address) = credential(&app.db, &input).await?;
    let code = input
        .verification_code
        .ok_or_else(|| bad("Saisissez le code reçu par e-mail."))?;
    let verified: Option<bool> = sqlx::query_scalar(
        "UPDATE cp_support_email_verification
         SET attempts = attempts + 1,
             verified_at = CASE WHEN code_hash = $3 THEN now() END
         WHERE ticket_id = $1 AND address = $2 AND verified_at IS NULL
           AND expires_at > now() AND attempts < 5
         RETURNING verified_at IS NOT NULL",
    )
    .bind(id)
    .bind(address)
    .bind(Sha256::digest(code.as_bytes()).to_vec())
    .fetch_optional(&app.db)
    .await?;
    if verified != Some(true) {
        return Err(bad("Ce code e-mail est incorrect, déjà utilisé ou expiré."));
    }
    Ok(Json(json!({"verified":true})))
}

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/support/guest/email/request",
            post(request_verification),
        )
        .route("/api/support/guest/email/verify", post(verify))
}

pub(super) fn enabled() -> bool {
    Mailer::configured().is_some()
}

pub(super) async fn add_status(pool: &PgPool, ticket: &mut Value) -> Result<(), Error> {
    let Some(id) = ticket["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(());
    };
    let (has_email, verified) = sqlx::query_as::<_, (bool, bool)>(
        "SELECT t.email IS NOT NULL, v.verified_at IS NOT NULL AND v.address = t.email
         FROM cp_support_tickets t LEFT JOIN cp_support_email_verification v ON v.ticket_id=t.id
         WHERE t.id=$1 AND t.owner IS NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .unwrap_or_default();
    ticket["email_notifications"] = json!(has_email && enabled());
    ticket["email_verified"] = json!(verified);
    Ok(())
}

pub(super) fn start(db: PgPool) {
    let Some(mailer) = Mailer::configured() else {
        return;
    };
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(5));
        loop {
            timer.tick().await;
            if send_one(&db, &mailer).await.is_err() {
                eprintln!("Support : la file e-mail est temporairement indisponible.");
            }
        }
    });
}

async fn send_one(db: &PgPool, mailer: &Mailer) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM cp_support_mail_queue WHERE created_at < now() - interval '1 day'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE cp_support_mail_queue SET failed_at=now(),verification_code=NULL
         WHERE kind='verify' AND created_at < now() - interval '15 minutes' AND delivered_at IS NULL AND failed_at IS NULL",
    )
    .execute(&mut *tx)
    .await?;
    let row = sqlx::query(
        "SELECT q.id,q.recipient,q.verification_code,t.reference
         FROM cp_support_mail_queue q JOIN cp_support_tickets t ON t.id=q.ticket_id
         WHERE q.delivered_at IS NULL AND q.failed_at IS NULL AND q.next_at<=now()
         ORDER BY q.next_at,q.id LIMIT 1 FOR UPDATE OF q SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(row) = row {
        let id: i64 = row.get("id");
        let reference: String = row.get("reference");
        let recipient: String = row.get("recipient");
        let body = match row.get::<Option<String>, _>("verification_code") {
            Some(code) => format!(
                "Code de vérification de l’adresse pour {reference} : {code}\n\nSaisissez-le dans le Centre de support dans les 15 minutes.\nVous pouvez ignorer ce message si vous n’avez pas demandé ce code."
            ),
            None => format!(
                "Une mise à jour est disponible pour le ticket {reference}.\n\nConsultez le Centre de support et de signalement de ChatPorter avec votre référence et votre code privé."
            ),
        };
        let success = matches!(
            tokio::time::timeout(Duration::from_secs(8), mailer.deliver(&recipient, &body)).await,
            Ok(Ok(()))
        );
        sqlx::query(
            "UPDATE cp_support_mail_queue SET attempts=attempts+1,
             next_at=now()+ interval '1 minute' * (attempts+1),
             delivered_at=CASE WHEN $2 THEN now() END,
             failed_at=CASE WHEN NOT $2 AND attempts>=4 THEN now() END,
             verification_code=CASE WHEN $2 OR attempts>=4 THEN NULL ELSE verification_code END
             WHERE id=$1",
        )
        .bind(id)
        .bind(success)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_email_cannot_add_headers_or_recipients() {
        assert!(valid_address("contact+support@example.org"));
        for invalid in [
            "test",
            "a@b",
            "-x@-b.org",
            "a@b.com,other@c.org",
            "a@b.org\nBcc: other@c.org",
        ] {
            assert!(!valid_address(invalid));
        }
    }
}
