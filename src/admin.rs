use super::*;

async fn require_admin(app: &App, headers: &HeaderMap) -> Result<Actor, Error> {
    let actor = identity(app, headers).await?;
    let local_server = actor.id.split_once(':').map(|(_, server)| server);
    if actor.role != "admin"
        || app.directory_server.as_deref().is_none()
        || local_server != app.directory_server.as_deref()
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Administration réservée aux Admins de l’établissement.".into(),
        ));
    }
    Ok(actor)
}

#[derive(Deserialize)]
pub(super) struct UsersQuery {
    q: Option<String>,
    offset: Option<i64>,
}

pub(super) async fn users(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let server = actor.id.split_once(':').unwrap().1;
    let q = query.q.as_deref().unwrap_or("").trim();
    if q.chars().count() > 100 {
        return Err(bad("Recherche trop longue."));
    }
    let offset = query.offset.unwrap_or(0).clamp(0, 100_000);
    if let Ok(token) = matrix_admin_token() {
        let page = synapse_users(&app, &token, server, q, offset, true).await?;
        let mut users = Vec::new();
        for profile in page.0 {
            let id = profile["id"].as_str().unwrap_or_default();
            let role = sqlx::query_scalar::<_, String>("SELECT role FROM cp_users WHERE mxid=$1")
                .bind(id)
                .fetch_optional(&app.db)
                .await?;
            users.push(json!({"id":id,"name":profile["name"],"role":role.as_deref().unwrap_or("standard"),
                "managed_role":role.is_some(),"deactivated":profile["deactivated"],"technical":profile["technical"]}));
        }
        return Ok(Json(
            json!({"users":users,"has_more":page.1,"next_offset":page.2,"actor":actor.id,"identity_ready":true}),
        ));
    }

    let rows = sqlx::query(
        "SELECT mxid,name,role FROM cp_users
         WHERE substring(mxid from position(':' in mxid)+1)=$1
         AND (strpos(lower(mxid),lower($2))>0 OR strpos(lower(name),lower($2))>0 OR $2='')
         ORDER BY lower(name),mxid LIMIT 51 OFFSET $3",
    )
    .bind(server)
    .bind(q)
    .bind(offset)
    .fetch_all(&app.db)
    .await?;
    let users: Vec<_> = rows.iter().take(50).map(|row| json!({
        "id":row.get::<String,_>("mxid"), "name":row.get::<String,_>("name"), "role":row.get::<String,_>("role")
    })).collect();
    Ok(Json(
        json!({"users":users,"has_more":rows.len()>50,"actor":actor.id}),
    ))
}

#[derive(Deserialize)]
pub(super) struct RoleChange {
    id: String,
    role: String,
    expected_role: String,
}

pub(super) async fn role(
    State(app): State<App>,
    headers: HeaderMap,
    Json(change): Json<RoleChange>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let server = actor.id.split_once(':').unwrap().1;
    if change.id.split_once(':').map(|(_, domain)| domain) != Some(server)
        || !matches!(
            change.role.as_str(),
            "standard" | "brancardier" | "regulateur" | "admin"
        )
    {
        return Err(bad("Compte ou rôle invalide."));
    }
    if change.id == actor.id {
        return Err(conflict("Un autre Admin doit modifier votre rôle."));
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(4832719001)")
        .execute(&mut *tx)
        .await?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT role FROM cp_users WHERE mxid=$1 FOR NO KEY UPDATE")
            .bind(&actor.id)
            .fetch_optional(&mut *tx)
            .await?;
    if current.as_deref() != Some("admin") {
        return Err(Error(StatusCode::FORBIDDEN, "Votre rôle a changé.".into()));
    }
    let previous: Option<String> =
        sqlx::query_scalar("SELECT role FROM cp_users WHERE mxid=$1 FOR NO KEY UPDATE")
            .bind(&change.id)
            .fetch_optional(&mut *tx)
            .await?;
    let previous = previous.ok_or_else(|| {
        Error(
            StatusCode::NOT_FOUND,
            "Compte ChatPorter introuvable.".into(),
        )
    })?;
    if previous != change.expected_role {
        return Err(conflict("Le rôle a changé. Actualisez la fiche."));
    }
    if previous != change.role {
        sqlx::query("UPDATE cp_users SET role=$1 WHERE mxid=$2")
            .bind(&change.role)
            .bind(&change.id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO cp_admin_audit(actor,target,previous_role,new_role) VALUES($1,$2,$3,$4)",
        )
        .bind(&actor.id)
        .bind(&change.id)
        .bind(previous)
        .bind(&change.role)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"role":change.role})))
}

pub(super) async fn audit(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let server = actor.id.split_once(':').unwrap().1;
    let rows = sqlx::query("SELECT actor,target,previous_role,new_role,created_at FROM cp_admin_audit WHERE substring(target from position(':' in target)+1)=$1 ORDER BY id DESC LIMIT 100")
        .bind(server).fetch_all(&app.db).await?;
    let operations = sqlx::query("SELECT actor,target,action,outcome,created_at FROM cp_account_operations WHERE substring(target from position(':' in target)+1)=$1 ORDER BY id DESC LIMIT 100")
        .bind(server).fetch_all(&app.db).await?;
    Ok(Json(
        json!({"account_events":operations.iter().map(|r|json!({
        "actor":r.get::<String,_>("actor"),"target":r.get::<String,_>("target"),
        "action":r.get::<String,_>("action"),"outcome":r.get::<String,_>("outcome"),
        "created_at":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")
    })).collect::<Vec<_>>(),"events":rows.iter().map(|r|json!({
        "actor":r.get::<String,_>("actor"),"target":r.get::<String,_>("target"),
        "previous_role":r.get::<String,_>("previous_role"),"new_role":r.get::<String,_>("new_role"),
        "created_at":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")
    })).collect::<Vec<_>>()}),
    ))
}

async fn synapse_users(
    app: &App,
    token: &str,
    server: &str,
    q: &str,
    offset: i64,
    include_disabled: bool,
) -> Result<(Vec<Value>, bool, Option<i64>), Error> {
    let mut url = matrix_admin_url(app, "v2", None, None)?;
    url.query_pairs_mut()
        .append_pair("from", &offset.to_string())
        .append_pair("limit", "50")
        .append_pair("guests", "false")
        .append_pair(
            "deactivated",
            if include_disabled { "true" } else { "false" },
        )
        .append_pair("name", q);
    let response = app
        .http
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| {
            Error(
                StatusCode::BAD_GATEWAY,
                "Annuaire Synapse indisponible.".into(),
            )
        })?;
    let data: Value = response
        .json()
        .await
        .map_err(|_| bad("Annuaire Synapse illisible."))?;
    let profiles = data["users"]
        .as_array()
        .ok_or_else(|| bad("Annuaire Synapse invalide."))?;
    let users = profiles
        .iter()
        .filter_map(|p| {
            let id = p["name"].as_str()?;
            if id.split_once(':').map(|(_, domain)| domain) != Some(server)
                || p["is_guest"].as_bool() == Some(true)
                || !include_disabled
                    && (p["deactivated"].as_bool() != Some(false)
                        || p["locked"].as_bool() == Some(true)
                        || p["admin"].as_bool() != Some(false))
            {
                return None;
            }
            Some(
                json!({"id":id,"name":p["displayname"].as_str().unwrap_or(id),
            "deactivated":p["deactivated"].as_bool().unwrap_or(true),
            "technical":p["admin"].as_bool().unwrap_or(true)}),
            )
        })
        .collect();
    let next = data["next_token"]
        .as_i64()
        .or_else(|| data["next_token"].as_str().and_then(|s| s.parse().ok()));
    Ok((users, next.is_some(), next))
}

pub(super) async fn staff(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let server = app
        .directory_server
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Annuaire non configuré.".into(),
            )
        })?;
    if actor.id.split_once(':').map(|(_, domain)| domain) != Some(server) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Annuaire réservé à l’établissement.".into(),
        ));
    }
    let q = query.q.as_deref().unwrap_or("").trim();
    if q.chars().count() > 100 {
        return Err(bad("Recherche trop longue."));
    }
    let token = matrix_admin_token()?;
    let (users, has_more, next_offset) = synapse_users(
        &app,
        &token,
        server,
        q,
        query.offset.unwrap_or(0).clamp(0, 100_000),
        false,
    )
    .await?;
    let results: Vec<_> = users
        .iter()
        .filter(|p| p["id"] != actor.id)
        .map(|p| json!({"id":p["id"],"name":p["name"]}))
        .collect();
    Ok(Json(
        json!({"users":results,"has_more":has_more,"next_offset":next_offset}),
    ))
}

#[derive(Deserialize)]
pub(super) struct AccountChange {
    id: String,
    action: String,
    name: Option<String>,
    password: Option<String>,
}

fn matrix_admin_url(
    app: &App,
    version: &str,
    id: Option<&str>,
    suffix: Option<&str>,
) -> Result<reqwest::Url, Error> {
    let mut url = reqwest::Url::parse(&app.matrix).map_err(|_| bad("Adresse Matrix invalide."))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| bad("Adresse Matrix invalide."))?;
        path.clear().extend(["_synapse", "admin", version, "users"]);
        if let Some(id) = id {
            path.push(id);
        }
        if let Some(suffix) = suffix {
            path.push(suffix);
        }
    }
    Ok(url)
}

fn matrix_admin_token() -> Result<String, Error> {
    env::var("CHATPORTER_SYNAPSE_ADMIN_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Gestion Synapse non configurée.".into(),
            )
        })
}

pub(super) async fn account(
    State(app): State<App>,
    headers: HeaderMap,
    Json(change): Json<AccountChange>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let token = matrix_admin_token()?;
    let server = actor.id.split_once(':').unwrap().1;
    let valid_id = change.id.split_once(':').is_some_and(|(local, domain)| {
        domain == server
            && local.strip_prefix('@').is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 100
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._=-/".contains(&b)
                    })
            })
    });
    if !valid_id || change.id == actor.id {
        return Err(bad("Choisissez un autre compte de l’établissement."));
    }
    if !matches!(
        change.action.as_str(),
        "create" | "deactivate" | "reactivate" | "logout" | "rename" | "reset_password"
    ) {
        return Err(bad("Action de compte inconnue."));
    }
    let name = change.name.as_deref().unwrap_or("").trim();
    if matches!(change.action.as_str(), "create" | "rename")
        && (name.is_empty() || name.chars().count() > 100)
    {
        return Err(bad("Indiquez un nom de 1 à 100 caractères."));
    }
    let password = change.password.as_deref().unwrap_or("");
    if matches!(
        change.action.as_str(),
        "create" | "reactivate" | "reset_password"
    ) && !(12..=256).contains(&password.chars().count())
    {
        return Err(bad("Le mot de passe doit comporter 12 à 256 caractères."));
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(4832719001)")
        .execute(&mut *tx)
        .await?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT role FROM cp_users WHERE mxid=$1 FOR NO KEY UPDATE")
            .bind(&actor.id)
            .fetch_optional(&mut *tx)
            .await?;
    if current.as_deref() != Some("admin") {
        return Err(Error(StatusCode::FORBIDDEN, "Votre rôle a changé.".into()));
    }
    let target_role: Option<String> =
        sqlx::query_scalar("SELECT role FROM cp_users WHERE mxid=$1 FOR NO KEY UPDATE")
            .bind(&change.id)
            .fetch_optional(&mut *tx)
            .await?;
    if target_role.as_deref() == Some("admin")
        && matches!(
            change.action.as_str(),
            "deactivate" | "logout" | "reset_password"
        )
    {
        return Err(conflict("Retirez d’abord le rôle Admin de ce compte."));
    }
    if change.action == "deactivate" {
        let assigned: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cp_requests WHERE assignment->>'assignee'=$1 AND assignment->>'status'<>'archived')")
            .bind(&change.id).fetch_one(&mut *tx).await?;
        if assigned {
            return Err(conflict(
                "Réaffectez les missions actives avant de désactiver le compte.",
            ));
        }
    }
    let url = matrix_admin_url(&app, "v2", Some(&change.id), None)?;
    let existing = app
        .http
        .get(url.clone())
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|_| Error(StatusCode::BAD_GATEWAY, "Synapse est indisponible.".into()))?;
    if change.action == "create" && existing.status().is_success() {
        return Err(conflict("Ce compte existe déjà."));
    }
    if change.action == "create" && existing.status() != StatusCode::NOT_FOUND
        || change.action != "create" && !existing.status().is_success()
    {
        return Err(Error(
            StatusCode::BAD_GATEWAY,
            "Synapse n’a pas confirmé l’état du compte.".into(),
        ));
    }
    if existing.status().is_success() {
        let profile: Value = existing
            .json()
            .await
            .map_err(|_| bad("Profil Matrix illisible."))?;
        if profile["admin"].as_bool() != Some(false) {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Les comptes techniques Synapse se gèrent séparément.".into(),
            ));
        }
    }
    let audit_id: i64 = sqlx::query_scalar("INSERT INTO cp_account_operations(actor,target,action,outcome) VALUES($1,$2,$3,'started') RETURNING id")
        .bind(&actor.id).bind(&change.id).bind(&change.action).fetch_one(&app.db).await?;
    let request = match change.action.as_str() {
        "create" => app
            .http
            .put(url)
            .json(&json!({"displayname":name,"password":password,"admin":false})),
        "rename" => app.http.put(url).json(&json!({"displayname":name})),
        "deactivate" => app.http.put(url).json(&json!({"deactivated":true})),
        "reactivate" => app
            .http
            .put(url)
            .json(&json!({"deactivated":false,"password":password})),
        "reset_password" => app
            .http
            .put(url)
            .json(&json!({"password":password,"logout_devices":true})),
        "logout" => {
            let response = app
                .http
                .get(matrix_admin_url(
                    &app,
                    "v2",
                    Some(&change.id),
                    Some("devices"),
                )?)
                .bearer_auth(&token)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|_| {
                    Error(
                        StatusCode::BAD_GATEWAY,
                        "Impossible de lister les sessions.".into(),
                    )
                })?;
            let data: Value = response
                .json()
                .await
                .map_err(|_| bad("Sessions Matrix illisibles."))?;
            let devices = data["devices"]
                .as_array()
                .ok_or_else(|| bad("Sessions Matrix invalides."))?;
            let ids: Vec<_> = devices
                .iter()
                .map(|device| {
                    device["device_id"]
                        .as_str()
                        .ok_or_else(|| bad("Identifiant de session manquant."))
                })
                .collect::<Result<_, _>>()?;
            app.http
                .post(matrix_admin_url(
                    &app,
                    "v2",
                    Some(&change.id),
                    Some("delete_devices"),
                )?)
                .json(&json!({"devices":ids}))
        }
        _ => unreachable!(),
    };
    let confirmed = request
        .bearer_auth(token)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());
    if confirmed && matches!(change.action.as_str(), "create" | "rename") {
        sqlx::query("INSERT INTO cp_users(mxid,name,role) VALUES($1,$2,'standard') ON CONFLICT(mxid) DO UPDATE SET name=excluded.name")
            .bind(&change.id).bind(name).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE cp_account_operations SET outcome=$1 WHERE id=$2")
        .bind(if confirmed {
            "completed"
        } else {
            "unconfirmed"
        })
        .bind(audit_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if !confirmed {
        return Err(Error(
            StatusCode::BAD_GATEWAY,
            "Action non confirmée par Synapse. Vérifiez l’état du compte avant de réessayer."
                .into(),
        ));
    }
    Ok(Json(json!({"status":"completed"})))
}

pub(super) async fn overview(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    require_admin(&app, &headers).await?;
    let rows = sqlx::query(
        "SELECT assignment->>'status' AS status, count(*) AS total FROM cp_requests GROUP BY 1",
    )
    .fetch_all(&app.db)
    .await?;
    let counts: serde_json::Map<String, Value> = rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("status"),
                json!(row.get::<i64, _>("total")),
            )
        })
        .collect();
    let matrix_ready = app
        .http
        .get(format!("{}/_matrix/client/versions", app.matrix))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success());
    Ok(Json(json!({
        "version":env!("CARGO_PKG_VERSION"),
        "matrix_ready":matrix_ready,
        "database_ready":true,
        "sih_connected":false,
        "requests":counts
    })))
}
