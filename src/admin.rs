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

pub(super) async fn access(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    require_admin(&app, &headers).await?;
    Ok(Json(json!({"allowed":true})))
}

#[derive(Deserialize)]
pub(super) struct UsersQuery {
    q: Option<String>,
    offset: Option<i64>,
    role: Option<String>,
    state: Option<String>,
}

pub(super) async fn users(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let server = actor.id.split_once(':').unwrap().1;
    let q = query.q.as_deref().unwrap_or("").trim();
    let role = query.role.as_deref();
    let state = query.state.as_deref();
    if q.chars().count() > 100
        || role.is_some_and(|r| !matches!(r, "standard" | "brancardier" | "regulateur" | "admin"))
        || state.is_some_and(|s| !matches!(s, "active" | "disabled" | "locked" | "unknown"))
    {
        return Err(bad("Critères de recherche invalides."));
    }
    let offset = query.offset.unwrap_or(0).clamp(0, 100_000);
    let matrix_token = matrix_admin_token().ok();
    let identity_ready = matrix_token.is_some();
    let (mut users, next_offset) = if let Some(token) = matrix_token {
        let identifier = q.strip_prefix('@');
        let exact_id = identifier.and_then(|id| id.split_once(':')).map(|_| q);
        let search = identifier
            .map(|id| id.split_once(':').map_or(id, |(local, _)| local))
            .unwrap_or(q);
        let filtered = role.is_some() || state.is_some() || exact_id.is_some();
        let mut cursor = if filtered { 0 } else { offset };
        let mut matched = Vec::new();
        let mut skipped = 0;
        let next_offset = loop {
            let (profiles, _, next) =
                synapse_users(&app, &token, server, search, cursor, true).await?;
            let ids: Vec<_> = profiles.iter().filter_map(|p| p["id"].as_str()).collect();
            let roles: std::collections::HashMap<String, String> =
                sqlx::query_as::<_, (String, String)>(
                    "SELECT mxid, role FROM cp_users WHERE mxid = ANY($1)",
                )
                .bind(&ids)
                .fetch_all(&app.db)
                .await?
                .into_iter()
                .collect();
            for mut profile in profiles {
                if exact_id.is_some_and(|id| {
                    !profile["id"]
                        .as_str()
                        .unwrap_or_default()
                        .eq_ignore_ascii_case(id)
                }) {
                    continue;
                }
                let managed = roles.get(profile["id"].as_str().unwrap_or_default());
                let profile_role = managed.map(String::as_str).unwrap_or("standard");
                let profile_state = match (
                    profile["deactivated"].as_bool(),
                    profile["locked"].as_bool(),
                ) {
                    (_, Some(true)) => "locked",
                    (Some(true), _) => "disabled",
                    (Some(false), _) => "active",
                    _ => "unknown",
                };
                if role.is_some_and(|r| r != profile_role)
                    || state.is_some_and(|s| s != profile_state)
                {
                    continue;
                }
                if filtered && skipped < offset {
                    skipped += 1;
                    continue;
                }
                profile["role"] = json!(profile_role);
                profile["state"] = json!(profile_state);
                profile["managed_role"] = json!(managed.is_some());
                matched.push(profile);
            }
            if !filtered {
                break next;
            }
            if matched.len() > 50 {
                matched.truncate(50);
                break Some(offset + 50);
            }
            match next {
                Some(value) if value > cursor => cursor = value,
                Some(_) => return Err(bad("Pagination Synapse invalide.")),
                None => break None,
            }
        };
        (matched, next_offset)
    } else {
        let rows = sqlx::query(
            "SELECT mxid,name,role FROM cp_users
             WHERE substring(mxid from position(':' in mxid)+1)=$1
             AND (strpos(lower(mxid),lower($2))>0 OR strpos(lower(name),lower($2))>0 OR $2='')
             AND ($4::text IS NULL OR role=$4)
             AND ($5::text IS NULL OR $5='unknown')
             ORDER BY lower(name),mxid LIMIT 51 OFFSET $3",
        )
        .bind(server)
        .bind(q)
        .bind(offset)
        .bind(role)
        .bind(state)
        .fetch_all(&app.db)
        .await?;
        let users: Vec<_> = rows
            .iter()
            .take(50)
            .map(|row| {
                json!({
                    "id":row.get::<String,_>("mxid"), "name":row.get::<String,_>("name"),
                    "role":row.get::<String,_>("role"), "state":"unknown"
                })
            })
            .collect();
        (users, (rows.len() > 50).then_some(offset + 50))
    };
    let ids: Vec<_> = users.iter().filter_map(|u| u["id"].as_str()).collect();
    let counts: std::collections::HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT assignment->>'assignee', count(*) FROM cp_requests
             WHERE assignment->>'status'<>'archived' AND assignment->>'assignee'=ANY($1)
             GROUP BY 1",
    )
    .bind(&ids)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();
    let profiles: std::collections::HashMap<String, Value> = sqlx::query_as::<_, (String, Value)>(
        "SELECT mxid, jsonb_build_object('job_title',job_title,'service_name',service_name)
             FROM cp_users WHERE mxid=ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();
    for user in &mut users {
        if let Some(profile) = user["id"].as_str().and_then(|id| profiles.get(id)) {
            user["professional_profile"] = profile.clone();
        }
        user["active_requests"] = json!(
            counts
                .get(user["id"].as_str().unwrap_or_default())
                .copied()
                .unwrap_or(0)
        );
    }
    Ok(Json(
        json!({"users":users,"has_more":next_offset.is_some(),"next_offset":next_offset,
        "actor":actor.id,"identity_ready":identity_ready}),
    ))
}

fn same_establishment(app: &App, id: &str) -> bool {
    app.directory_server.as_deref().is_some_and(|server| {
        id.strip_prefix('@')
            .and_then(|id| id.split_once(':'))
            .is_some_and(|(local, domain)| !local.is_empty() && domain == server)
    })
}

pub(super) async fn professional_profile(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    if !same_establishment(&app, &actor.id) || !same_establishment(&app, &id) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Profil réservé à l’établissement.".into(),
        ));
    }
    let profile = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('job_title',job_title,'service_name',service_name)
         FROM cp_users WHERE mxid=$1",
    )
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    Ok(Json(profile.unwrap_or_else(|| json!({}))))
}

#[derive(Deserialize)]
pub(super) struct ProfessionalProfileChange {
    job_title: String,
    service_name: String,
}

pub(super) async fn update_professional_profile(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(change): Json<ProfessionalProfileChange>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    if !same_establishment(&app, &id) {
        return Err(bad("Compte hors établissement."));
    }
    let job = profile_field(&change.job_title)?;
    let service = profile_field(&change.service_name)?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(4832719001)")
        .execute(&mut *tx)
        .await?;
    let role = sqlx::query_scalar::<_, String>("SELECT role FROM cp_users WHERE mxid=$1")
        .bind(&actor.id)
        .fetch_optional(&mut *tx)
        .await?;
    if role.as_deref() != Some("admin") {
        return Err(Error(StatusCode::FORBIDDEN, "Votre rôle a changé.".into()));
    }
    let updated = sqlx::query("UPDATE cp_users SET job_title=$2, service_name=$3 WHERE mxid=$1")
        .bind(&id)
        .bind(job)
        .bind(service)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(Error(
            StatusCode::NOT_FOUND,
            "Compte ChatPorter introuvable.".into(),
        ));
    }
    let event: i64 = sqlx::query_scalar(
        "INSERT INTO cp_professional_profile_audit(actor,target) VALUES($1,$2) RETURNING id",
    )
    .bind(&actor.id)
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"job_title":job,"service_name":service,"event":format!("profile-{event}")}),
    ))
}

fn profile_field(value: &str) -> Result<Option<&str>, Error> {
    let value = value.trim();
    if value.chars().count() > 100 || value.chars().any(char::is_control) {
        return Err(bad(
            "Le poste et le service doivent tenir sur une ligne de 100 caractères.",
        ));
    }
    Ok((!value.is_empty()).then_some(value))
}

pub(super) async fn missions(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    if id.split_once(':').map(|(_, domain)| domain)
        != actor.id.split_once(':').map(|(_, domain)| domain)
    {
        return Err(bad("Compte hors établissement."));
    }
    let rows = sqlx::query(&format!(
        "SELECT {REFERENCE_SQL} AS reference, assignment->>'status' AS status
         FROM cp_requests r WHERE assignment->>'assignee'=$1
         AND assignment->>'status'<>'archived' ORDER BY created_at DESC"
    ))
    .bind(id)
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({"requests":rows.iter().map(|r| json!({
        "reference":r.get::<String,_>("reference"), "status":r.get::<String,_>("status")
    })).collect::<Vec<_>>()})))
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
    if let Ok(token) = matrix_admin_token() {
        let response = app
            .http
            .get(matrix_admin_url(&app, "v2", Some(&change.id), None)?)
            .bearer_auth(token)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| {
                Error(
                    StatusCode::BAD_GATEWAY,
                    "État du compte Matrix non confirmé.".into(),
                )
            })?;
        let profile: Value = response.json().await.map_err(|_| {
            Error(
                StatusCode::BAD_GATEWAY,
                "État du compte Matrix illisible.".into(),
            )
        })?;
        if profile["admin"].as_bool() != Some(false) {
            return Err(conflict("Le rôle d’un compte technique est protégé."));
        }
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
    let mut event = None;
    if previous != change.role {
        sqlx::query("UPDATE cp_users SET role=$1 WHERE mxid=$2")
            .bind(&change.role)
            .bind(&change.id)
            .execute(&mut *tx)
            .await?;
        let event_id: i64 = sqlx::query_scalar(
            "INSERT INTO cp_admin_audit(actor,target,previous_role,new_role) VALUES($1,$2,$3,$4) RETURNING id",
        )
        .bind(&actor.id)
        .bind(&change.id)
        .bind(previous)
        .bind(&change.role)
        .fetch_one(&mut *tx)
        .await?;
        event = Some(format!("role-{event_id}"));
    }
    tx.commit().await?;
    Ok(Json(json!({"role":change.role,"event":event})))
}

#[derive(Deserialize)]
pub(super) struct AuditQuery {
    from: Option<chrono::NaiveDate>,
    to: Option<chrono::NaiveDate>,
    action: Option<String>,
    target: Option<String>,
    outcome: Option<String>,
    event: Option<String>,
    offset: Option<i64>,
}

pub(super) async fn audit(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filter): Query<AuditQuery>,
) -> Result<Json<Value>, Error> {
    let actor = require_admin(&app, &headers).await?;
    let server = actor.id.split_once(':').unwrap().1;
    let rows = sqlx::query("SELECT actor,target,previous_role,new_role,created_at FROM cp_admin_audit WHERE substring(target from position(':' in target)+1)=$1 ORDER BY id DESC LIMIT 100")
        .bind(server).fetch_all(&app.db).await?;
    let operations = sqlx::query("SELECT actor,target,action,outcome,created_at FROM cp_account_operations WHERE substring(target from position(':' in target)+1)=$1 ORDER BY id DESC LIMIT 100")
        .bind(server).fetch_all(&app.db).await?;
    let mut response = json!({"account_events":operations.iter().map(|r|json!({
        "actor":r.get::<String,_>("actor"),"target":r.get::<String,_>("target"),
        "action":r.get::<String,_>("action"),"outcome":r.get::<String,_>("outcome"),
        "created_at":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")
    })).collect::<Vec<_>>(),"events":rows.iter().map(|r|json!({
        "actor":r.get::<String,_>("actor"),"target":r.get::<String,_>("target"),
        "previous_role":r.get::<String,_>("previous_role"),"new_role":r.get::<String,_>("new_role"),
        "created_at":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")
    })).collect::<Vec<_>>()});
    if filter
        .from
        .zip(filter.to)
        .is_some_and(|(from, to)| from > to)
    {
        return Err(bad("Période du journal invalide."));
    }
    let offset = filter.offset.unwrap_or(0).clamp(0, 100_000);
    let entries = sqlx::query_as::<_, (Value,)>(
        "WITH events AS (
            SELECT 'role-'||id AS event, actor,target,'role' AS action,'completed' AS outcome,
                   previous_role,new_role,created_at FROM cp_admin_audit
            UNION ALL
            SELECT 'account-'||id,actor,target,action,outcome,NULL,NULL,created_at FROM cp_account_operations
            UNION ALL
            SELECT 'profile-'||id,actor,target,'professional_profile','completed',NULL,NULL,created_at
            FROM cp_professional_profile_audit
         )
         SELECT to_jsonb(e) FROM events e
         WHERE substring(target from position(':' in target)+1)=$1
           AND ($2::date IS NULL OR created_at >= ($2::date::timestamp AT TIME ZONE 'Europe/Paris'))
           AND ($3::date IS NULL OR created_at < (($3::date + 1)::timestamp AT TIME ZONE 'Europe/Paris'))
           AND ($4::text IS NULL OR action=$4)
           AND ($5::text IS NULL OR strpos(lower(target),lower($5))>0)
           AND ($6::text IS NULL OR outcome=$6)
           AND ($7::text IS NULL OR event=$7)
         ORDER BY created_at DESC, event DESC LIMIT 51 OFFSET $8",
    )
    .bind(server).bind(filter.from).bind(filter.to).bind(filter.action).bind(filter.target)
    .bind(filter.outcome).bind(filter.event).bind(offset).fetch_all(&app.db).await?;
    response["has_more"] = json!(entries.len() > 50);
    response["entries"] = json!(
        entries
            .into_iter()
            .take(50)
            .map(|(entry,)| entry)
            .collect::<Vec<_>>()
    );
    Ok(Json(response))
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
            "deactivated":p["deactivated"].as_bool(), "locked":p["locked"].as_bool(),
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
    job_title: Option<String>,
    service_name: Option<String>,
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
    let (job, service) = if change.action == "create" {
        (
            profile_field(change.job_title.as_deref().unwrap_or_default())?,
            profile_field(change.service_name.as_deref().unwrap_or_default())?,
        )
    } else {
        (None, None)
    };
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
    if confirmed && change.action == "create" {
        sqlx::query("INSERT INTO cp_users(mxid,name,role,job_title,service_name) VALUES($1,$2,'standard',$3,$4)
                     ON CONFLICT(mxid) DO UPDATE SET name=excluded.name,job_title=excluded.job_title,service_name=excluded.service_name")
            .bind(&change.id).bind(name).bind(job).bind(service).execute(&mut *tx).await?;
    } else if confirmed && change.action == "rename" {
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
    Ok(Json(
        json!({"status":"completed", "event":format!("account-{audit_id}")}),
    ))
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
    .await;
    let database_ready = rows.is_ok();
    let counts: serde_json::Map<String, Value> = rows
        .unwrap_or_default()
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
        "database_ready":database_ready,
        "identity_ready":matrix_admin_token().is_ok(),
        "checked_at":chrono::Utc::now(),
        "sih_connected":false,
        "requests":counts
    })))
}
