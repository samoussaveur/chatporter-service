mod activity;
mod admin;
mod archives;
mod request_filters;
mod support;
mod support_mail;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chatporter_service::workflow::{Action, Actor, Assignment, Status, apply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgPoolOptions};
use std::{env, time::Duration};
use tower_http::{cors::CorsLayer, services::ServeDir};
use uuid::Uuid;

#[derive(Clone)]
struct App {
    db: PgPool,
    http: reqwest::Client,
    matrix: String,
    directory_server: Option<String>,
    contacts_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}
struct Error(StatusCode, String);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Le service ne peut pas enregistrer cette opération. Réessayez avec le même envoi."
                .into(),
        )
    }
}
fn bad(message: &str) -> Error {
    Error(StatusCode::BAD_REQUEST, message.into())
}
fn conflict(message: &str) -> Error {
    Error(StatusCode::CONFLICT, message.into())
}

async fn identity(app: &App, headers: &HeaderMap) -> Result<Actor, Error> {
    let token = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            Error(
                StatusCode::UNAUTHORIZED,
                "Connectez-vous pour accéder aux demandes.".into(),
            )
        })?;
    let response = app
        .http
        .get(format!("{}/_matrix/client/v3/account/whoami", app.matrix))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Le serveur de connexion est temporairement indisponible.".into(),
            )
        })?;
    if !response.status().is_success() {
        return Err(Error(
            StatusCode::UNAUTHORIZED,
            "Votre session a expiré. Reconnectez-vous.".into(),
        ));
    }
    let data: Value = response.json().await.map_err(|_| {
        Error(
            StatusCode::BAD_GATEWAY,
            "Réponse de connexion invalide.".into(),
        )
    })?;
    let id = data["user_id"]
        .as_str()
        .ok_or_else(|| Error(StatusCode::UNAUTHORIZED, "Session invalide.".into()))?;
    sqlx::query(
        "INSERT INTO cp_users(mxid,name,role) VALUES($1,$1,'standard') ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .execute(&app.db)
    .await?;
    let row = sqlx::query("SELECT name,role FROM cp_users WHERE mxid=$1")
        .bind(id)
        .fetch_one(&app.db)
        .await?;
    Ok(Actor {
        id: id.into(),
        name: row.get("name"),
        role: row.get("role"),
    })
}

#[derive(Deserialize)]
struct DirectoryQuery {
    q: String,
    limit: Option<usize>,
}
async fn directory(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<DirectoryQuery>,
) -> Result<Json<chatporter_service::directory::DirectoryResults>, Error> {
    let actor = identity(&app, &headers).await?;
    let server = app
        .directory_server
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "L’annuaire de l’établissement n’est pas configuré.".into(),
            )
        })?;
    if actor
        .id
        .strip_prefix('@')
        .and_then(|id| id.split_once(':'))
        .map(|(_, domain)| domain)
        != Some(server)
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Cet annuaire est réservé aux comptes de l’établissement.".into(),
        ));
    }
    let term = query.q.trim();
    if term.is_empty() || term.chars().count() > 100 {
        return Err(bad(
            "Saisissez un nom ou identifiant de 1 à 100 caractères.",
        ));
    }
    let limit = query.limit.unwrap_or(20);
    if !(1..=200).contains(&limit) {
        return Err(bad("Limite de recherche invalide."));
    }
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| Error(StatusCode::UNAUTHORIZED, "Session invalide.".into()))?;
    let response = app
        .http
        .post(format!(
            "{}/_matrix/client/v3/user_directory/search",
            app.matrix
        ))
        .bearer_auth(token)
        .json(&json!({"search_term":term,"limit":1000}))
        .send()
        .await
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "L’annuaire est temporairement indisponible.".into(),
            )
        })?;
    if !response.status().is_success() {
        return Err(Error(
            StatusCode::BAD_GATEWAY,
            "La recherche dans l’annuaire a échoué. Réessayez.".into(),
        ));
    }
    #[derive(Deserialize)]
    struct MatrixDirectory {
        results: Vec<chatporter_service::directory::DirectoryUser>,
        limited: bool,
    }
    let data: MatrixDirectory = response.json().await.map_err(|_| {
        Error(
            StatusCode::BAD_GATEWAY,
            "Réponse de l’annuaire invalide.".into(),
        )
    })?;
    Ok(Json(chatporter_service::directory::restrict(
        data.results,
        server,
        &actor.id,
        limit,
        data.limited,
    )))
}

fn contact_url(app: &App, owner: &str) -> Result<reqwest::Url, Error> {
    let mut url =
        reqwest::Url::parse(&app.matrix).map_err(|_| bad("Configuration Matrix invalide."))?;
    url.path_segments_mut()
        .map_err(|_| bad("Configuration Matrix invalide."))?
        .clear()
        .extend([
            "_matrix",
            "client",
            "v3",
            "user",
            owner,
            "account_data",
            "org.chatporter.personal_contacts",
        ]);
    Ok(url)
}
fn session_token(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| Error(StatusCode::UNAUTHORIZED, "Session invalide.".into()))
}
async fn read_contacts(app: &App, owner: &str, token: &str) -> Result<Vec<Value>, Error> {
    let response = app
        .http
        .get(contact_url(app, owner)?)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Le carnet de contacts est temporairement indisponible.".into(),
            )
        })?;
    let status = response.status();
    let data: Value = response.json().await.map_err(|_| {
        Error(
            StatusCode::BAD_GATEWAY,
            "Réponse du carnet invalide.".into(),
        )
    })?;
    if status == reqwest::StatusCode::NOT_FOUND && data["errcode"] == "M_NOT_FOUND" {
        return Ok(vec![]);
    }
    if !status.is_success() {
        return Err(Error(
            StatusCode::BAD_GATEWAY,
            "Impossible de lire le carnet de contacts.".into(),
        ));
    }
    data["contacts"].as_array().cloned().ok_or_else(|| {
        Error(
            StatusCode::BAD_GATEWAY,
            "Réponse du carnet invalide.".into(),
        )
    })
}
async fn contacts_get(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let contacts = read_contacts(&app, &actor.id, session_token(&headers)?).await?;
    Ok(Json(
        json!({"id":actor.id,"owner":actor.id,"contacts":contacts}),
    ))
}
#[derive(Deserialize)]
struct ContactBatch {
    contacts: Vec<Value>,
}
async fn contacts_post(
    State(app): State<App>,
    headers: HeaderMap,
    Json(batch): Json<ContactBatch>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let token = session_token(&headers)?;
    // Serialise read/merge/write within this service, including concurrent devices.
    let _guard = app.contacts_lock.lock().await;
    let existing = read_contacts(&app, &actor.id, token).await?;
    let contacts = chatporter_service::contacts::merge(existing, batch.contacts).map_err(bad)?;
    let response = app
        .http
        .put(contact_url(&app, &actor.id)?)
        .bearer_auth(token)
        .json(&json!({"contacts":contacts}))
        .send()
        .await
        .map_err(|_| {
            Error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Le contact n’a pas été confirmé. Réessayez.".into(),
            )
        })?;
    if !response.status().is_success() {
        return Err(Error(
            StatusCode::BAD_GATEWAY,
            "Impossible d’enregistrer le contact.".into(),
        ));
    }
    Ok(Json(
        json!({"id":actor.id,"owner":actor.id,"contacts":contacts}),
    ))
}

#[derive(Clone, Serialize, Deserialize)]
struct AdditionalDestination {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<Value>,
}

#[derive(Clone, Serialize, Deserialize)]
struct TransportData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_type: Option<String>,
    last_name: String,
    first_name: String,
    sex: String,
    origin: String,
    destination: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    additional_destinations: Vec<AdditionalDestination>,
    mode: String,
    oxygen: bool,
    oxygen_setting: String,
    perfused: bool,
    equipment: String,
    notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    form_version: Option<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    birth_date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    used_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    ipp: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    ins: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    timing: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    appointment_date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    appointment_time: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    protocol: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    practitioner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_location: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination_location: Option<Value>,
}
impl TransportData {
    fn validate(&self) -> Result<(), Error> {
        if self.form_version.is_some_and(|v| v != 2) {
            return Err(bad("Version du formulaire inconnue."));
        }
        let patient_transport = match self.request_type.as_deref() {
            None | Some("patient_transfer" | "transfer_assistance") => true,
            Some("specimen" | "equipment") => false,
            _ => return Err(bad("Type de demande inconnu.")),
        };
        if !self.additional_destinations.is_empty()
            && (self.request_type.as_deref() != Some("specimen") || self.form_version != Some(2))
        {
            return Err(bad(
                "Les destinations multiples sont réservées aux prélèvements.",
            ));
        }
        if self
            .additional_destinations
            .iter()
            .any(|destination| destination.name.trim().is_empty() || destination.name.len() > 250)
        {
            return Err(bad(
                "Renseignez chaque destination (250 caractères maximum).",
            ));
        }
        let has_patient_identity = patient_transport
            || [
                &self.last_name,
                &self.first_name,
                &self.used_name,
                &self.birth_date,
                &self.ipp,
                &self.ins,
                &self.sex,
            ]
            .iter()
            .any(|value| !value.trim().is_empty());
        if !patient_transport
            && (self.form_version != Some(2)
                || self.oxygen
                || self.perfused
                || [
                    &self.mode,
                    &self.oxygen_setting,
                    &self.protocol,
                    &self.practitioner,
                ]
                .iter()
                .any(|value| !value.trim().is_empty()))
        {
            return Err(bad(
                "Les conditions de transport du patient ne s’appliquent pas à ce type de demande.",
            ));
        }
        if self.form_version == Some(2) {
            if has_patient_identity {
                let date = chrono::NaiveDate::parse_from_str(&self.birth_date, "%d/%m/%Y")
                    .map_err(|_| bad("Date de naissance invalide : utilisez JJ/MM/AAAA."))?;
                if date > chrono::Utc::now().date_naive() {
                    return Err(bad("La date de naissance ne peut pas être future."));
                }
            }
            if self.destination.trim().is_empty() {
                return Err(bad("La destination est obligatoire."));
            }
            if !matches!(self.timing.as_str(), "immediate" | "scheduled") {
                return Err(bad("Choisissez le type de demande."));
            }
            if self.timing == "scheduled" {
                chrono::NaiveDate::parse_from_str(&self.appointment_date, "%Y-%m-%d")
                    .map_err(|_| bad("Date du rendez-vous invalide."))?;
                chrono::NaiveTime::parse_from_str(&self.appointment_time, "%H:%M")
                    .map_err(|_| bad("Heure du rendez-vous invalide."))?;
            } else if !self.appointment_date.is_empty() || !self.appointment_time.is_empty() {
                return Err(bad("Un transport immédiat ne contient pas de rendez-vous."));
            }
        }
        for value in [
            &self.birth_date,
            &self.used_name,
            &self.ipp,
            &self.ins,
            &self.timing,
            &self.appointment_date,
            &self.appointment_time,
            &self.practitioner,
        ] {
            if value.len() > 1000 {
                return Err(bad("Un champ d’identité ou d’horaire est trop long."));
            }
        }
        if self.protocol.len() > 4000 {
            return Err(bad("Le protocole dépasse 4 000 caractères."));
        }
        let locations: Vec<Value> = serde_json::from_str(include_str!("transport_locations.json"))
            .expect("valid location reference");
        for (location, label) in [
            (&self.origin_location, &self.origin),
            (&self.destination_location, &self.destination),
        ]
        .into_iter()
        .chain(
            self.additional_destinations
                .iter()
                .map(|destination| (&destination.location, &destination.name)),
        ) {
            if let Some(location) = location
                && (!locations.contains(location)
                    || location["full_name"].as_str() != Some(label.as_str()))
            {
                return Err(bad(
                    "La localisation sélectionnée ne correspond pas au référentiel fourni.",
                ));
            }
        }
        if self.origin.trim().is_empty() || self.origin.len() > 250 {
            return Err(bad(
                "Le lieu de départ est obligatoire (250 caractères maximum).",
            ));
        }
        if has_patient_identity {
            for value in [&self.last_name, &self.first_name, &self.sex] {
                if value.trim().is_empty() || value.len() > 250 {
                    return Err(bad(
                        "Nom, prénom, sexe et localisation sont obligatoires (250 caractères maximum).",
                    ));
                }
            }
        }
        if patient_transport {
            if !matches!(
                self.mode.as_str(),
                "marche" | "brancard" | "fauteuil" | "lit" | "a_determiner"
            ) {
                return Err(bad("Choisissez un mode de transport."));
            }
        }
        if self.oxygen && self.oxygen_setting.trim().is_empty() {
            return Err(bad("Renseignez le réglage d’oxygène prescrit."));
        }
        if [
            &self.destination,
            &self.oxygen_setting,
            &self.equipment,
            &self.notes,
        ]
        .iter()
        .any(|v| v.len() > 4000)
        {
            return Err(bad("Un champ dépasse 4 000 caractères."));
        }
        Ok(())
    }
}
fn row_json(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"reference":row.get::<String,_>("reference"),"request_number":row.get::<i64,_>("request_number"),"creator":row.get::<String,_>("creator"),"data":row.get::<Value,_>("data"),"assignment":row.get::<Value,_>("assignment"),"version":row.get::<i64,_>("version"),"created_at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"updated_at":row.get::<chrono::DateTime<chrono::Utc>,_>("updated_at"),"assignee_name":row.get::<Option<String>,_>("assignee_name")})
}
const REFERENCE_SQL: &str = "'BR-HpC-' || lpad(r.request_number::text, GREATEST(3, length(r.request_number::text)), '0') || '-' || to_char(r.created_at AT TIME ZONE 'Europe/Paris', 'DD-MM-YYYY')";
fn select_requests() -> String {
    format!(
        "SELECT r.*,u.name as assignee_name,{REFERENCE_SQL} AS reference FROM cp_requests r LEFT JOIN cp_users u ON u.mxid=r.assignment->>'assignee'"
    )
}
async fn detail(app: &App, id: Uuid) -> Result<Value, Error> {
    // Keep the displayed state and its history in one consistent database snapshot.
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(&format!(
        "SELECT request.*, author.name AS creator_name
         FROM ({}) request JOIN cp_users author ON author.mxid=request.creator
         WHERE request.id=$1",
        select_requests()
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| Error(StatusCode::NOT_FOUND, "Demande introuvable.".into()))?;
    let events=sqlx::query("SELECT id,actor,actor_name,kind,content,created_at FROM cp_events WHERE request_id=$1 ORDER BY id").bind(id).fetch_all(&mut *tx).await?;
    let mut value = row_json(&row);
    value["creator_name"] = json!(row.get::<String, _>("creator_name"));
    value["events"]=json!(events.iter().map(|r|json!({"id":r.get::<i64,_>("id"),"actor":r.get::<String,_>("actor"),"actor_name":r.get::<String,_>("actor_name"),"kind":r.get::<String,_>("kind"),"content":r.get::<Value,_>("content"),"created_at":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")})).collect::<Vec<_>>());
    tx.commit().await?;
    Ok(value)
}
async fn event(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    actor: &Actor,
    kind: &str,
    content: Value,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO cp_events(request_id,actor,actor_name,kind,content) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(id)
    .bind(&actor.id)
    .bind(&actor.name)
    .bind(kind)
    .bind(content)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
fn fingerprint<T: Serialize>(input: &T) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(input).expect("serializable input"))
    )
}
async fn operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    op: Uuid,
    fp: &str,
) -> Result<Option<Uuid>, Error> {
    // Serialize every operation with the same key, including retries of creation.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("{}:{op}", actor.id))
        .execute(&mut **tx)
        .await?;
    if sqlx::query("SELECT 1 FROM cp_deleted_operations WHERE actor=$1 AND operation_id=$2")
        .bind(&actor.id)
        .bind(op)
        .fetch_optional(&mut **tx)
        .await?
        .is_some()
    {
        return Err(Error(
            StatusCode::GONE,
            "Cette opération concerne une demande supprimée définitivement.".into(),
        ));
    }
    let previous = sqlx::query(
        "SELECT fingerprint,request_id FROM cp_operations WHERE actor=$1 AND operation_id=$2",
    )
    .bind(&actor.id)
    .bind(op)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(row) = previous {
        if row.get::<String, _>("fingerprint") != fp {
            return Err(conflict(
                "Cet identifiant d’envoi a déjà été utilisé pour une autre opération.",
            ));
        }
        return Ok(Some(row.get("request_id")));
    }
    Ok(None)
}
async fn save_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    op: Uuid,
    fp: &str,
    id: Uuid,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO cp_operations(actor,operation_id,fingerprint,request_id) VALUES($1,$2,$3,$4)",
    )
    .bind(&actor.id)
    .bind(op)
    .bind(fp)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
async fn me(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    Ok(Json(
        json!({"id":actor.id,"name":actor.name,"role":actor.role,"manage":actor.manager(),"regulate":actor.regulator()}),
    ))
}
const ACTIVE_REQUEST_STATES: &[&str] = &["waiting", "in_progress", "instruction"];
fn personal_request_states(filter: Option<&str>) -> Result<Vec<String>, Error> {
    let Some(filter) = filter else {
        return Ok(ACTIVE_REQUEST_STATES
            .iter()
            .map(|state| (*state).into())
            .collect());
    };
    if filter.is_empty() {
        return Ok(Vec::new());
    }
    let mut states = Vec::new();
    for state in filter.split(',') {
        if !ACTIVE_REQUEST_STATES.contains(&state) && state != "archived" {
            return Err(bad("État indisponible dans vos demandes."));
        }
        if !states.iter().any(|existing| existing == state) {
            states.push(state.to_string());
        }
    }
    Ok(states)
}

#[derive(Deserialize)]
struct Listing {
    status: Option<String>,
    states: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
    include_metrics: Option<bool>,
    summary_only: Option<bool>,
    #[serde(flatten)]
    filters: request_filters::RequestFilters,
}
#[cfg(test)]
mod request_scope_tests {
    use super::*;

    #[test]
    fn personal_state_filters_default_to_active_and_support_owned_archives() {
        assert_eq!(
            personal_request_states(None).ok().unwrap(),
            ACTIVE_REQUEST_STATES
        );
        assert_eq!(
            personal_request_states(Some("archived,instruction,archived"))
                .ok()
                .unwrap(),
            ["archived", "instruction"]
        );
        assert!(personal_request_states(Some("invalid")).is_err());
        assert!(personal_request_states(Some("")).ok().unwrap().is_empty());
    }
}

async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let status = query.status.unwrap_or_else(|| "waiting".into());
    if !matches!(
        status.as_str(),
        "waiting" | "in_progress" | "instruction" | "archived" | "mine"
    ) {
        return Err(bad("État inconnu."));
    }
    let personal = status == "mine";
    let manager = actor.manager();
    let personal_states = if personal {
        personal_request_states(query.states.as_deref())?
    } else {
        Vec::new()
    };
    let search = format!(
        "%{}%",
        query
            .q
            .unwrap_or_default()
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let offset = query.offset.unwrap_or(0).max(0);
    let filters = query.filters.validate()?;
    let include_metrics = query.include_metrics.unwrap_or(true);
    let summary_only = query.summary_only.unwrap_or(false);
    let timestamp = if status == "archived" {
        "r.archived_at"
    } else {
        "r.created_at"
    };
    let match_count = if include_metrics {
        ", count(*) OVER () AS match_count"
    } else {
        ""
    };
    let order = if filters.by_appointment {
        "r.data->>'appointment_date', r.data->>'appointment_time', r.created_at DESC, r.id"
    } else if filters.oldest_first {
        "r.created_at ASC, r.id"
    } else {
        "r.created_at DESC, r.id"
    };
    let predicate = request_filters::predicate(8, timestamp);
    let rows = if summary_only {
        Vec::new()
    } else {
        sqlx::query(&format!(
        "SELECT r.*{match_count} FROM ({}) AS r
         WHERE (
             (NOT $6 AND r.assignment->>'status'=$1) OR
             ($6 AND r.assignment->>'status'=ANY($5)
                 AND (r.creator=$4 OR ($7
                       AND r.assignment->>'status' IN ('in_progress','instruction')
                       AND r.assignment->>'assignee'=$4)))
         )
           AND (
               $2 = '%%' OR r.data->>'last_name' ILIKE $2 OR r.data->>'first_name' ILIKE $2
               OR r.data->>'origin' ILIKE $2 OR r.data->>'destination' ILIKE $2
               OR EXISTS (SELECT 1 FROM jsonb_array_elements(r.data->'additional_destinations') AS place
                          WHERE place->>'name' ILIKE $2)
               OR r.id::text ILIKE $2 OR r.reference ILIKE $2
           )
         {predicate}
         ORDER BY {order} LIMIT 101 OFFSET $3",
        select_requests()
    ))
    .bind(&status)
    .bind(search)
    .bind(offset)
    .bind(&actor.id)
    .bind(&personal_states)
    .bind(personal)
    .bind(manager)
    .bind(&filters.origin)
    .bind(&filters.destination)
    .bind(&filters.kinds)
    .bind(&filters.timing)
    .bind(filters.from)
    .bind(filters.to)
    .fetch_all(&app.db)
    .await?
    };
    let mut result = json!({
        "items": rows.iter().take(100).map(row_json).collect::<Vec<_>>(),
        "more": rows.len() > 100
    });
    if !include_metrics {
        return Ok(Json(result));
    }
    let counts = sqlx::query(
        "SELECT assignment->>'status' AS status, count(*) AS count,
                count(*) FILTER (WHERE creator=$1 OR ($2
                    AND assignment->>'status' IN ('in_progress','instruction')
                    AND assignment->>'assignee'=$1)) AS own_count
         FROM cp_requests GROUP BY assignment->>'status'",
    )
    .bind(&actor.id)
    .bind(manager)
    .fetch_all(&app.db)
    .await?;
    let mut own_active = 0;
    let mut totals = serde_json::Map::new();
    let mut personal_counts = serde_json::Map::new();
    for row in counts {
        let status: String = row.get("status");
        let own_count: i64 = row.get("own_count");
        if ACTIVE_REQUEST_STATES.contains(&status.as_str()) {
            own_active += own_count;
        }
        personal_counts.insert(status.clone(), json!(own_count));
        totals.insert(status, json!(row.get::<i64, _>("count")));
    }
    totals.insert("mine".into(), json!(own_active));
    if !summary_only {
        result["total"] = json!(
            rows.first()
                .map_or(0, |row| row.get::<i64, _>("match_count"))
        );
    }
    result["counts"] = json!(totals);
    result["personal_counts"] = json!(personal_counts);
    Ok(Json(result))
}
async fn get_detail(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    identity(&app, &headers).await?;
    Ok(Json(detail(&app, id).await?))
}
#[derive(Deserialize, Serialize)]
struct Create {
    operation_id: Uuid,
    data: TransportData,
}
async fn create(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    input.data.validate()?;
    let fp = fingerprint(&input);
    let mut tx = app.db.begin().await?;
    if let Some(id) = operation(&mut tx, &actor, input.operation_id, &fp).await? {
        tx.commit().await?;
        return Ok(Json(detail(&app, id).await?));
    }
    let id = Uuid::new_v4();
    let assignment = Assignment {
        status: Status::Waiting,
        assignee: None,
        reason: None,
    };
    sqlx::query("INSERT INTO cp_requests(id,creator,data,assignment) VALUES($1,$2,$3,$4)")
        .bind(id)
        .bind(&actor.id)
        .bind(json!(input.data))
        .bind(json!(assignment))
        .execute(&mut *tx)
        .await?;
    event(
        &mut tx,
        id,
        &actor,
        "created",
        json!({"assignment":assignment}),
    )
    .await?;
    save_operation(&mut tx, &actor, input.operation_id, &fp, id).await?;
    tx.commit().await?;
    Ok(Json(detail(&app, id).await?))
}
#[derive(Deserialize, Serialize)]
struct Mutation {
    operation_id: Uuid,
    expected_version: i64,
    action: Action,
}
async fn mutate(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<Mutation>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let fp = fingerprint(&json!({"request":id,"input":input}));
    let mut tx = app.db.begin().await?;
    if let Some(previous) = operation(&mut tx, &actor, input.operation_id, &fp).await? {
        tx.commit().await?;
        return Ok(Json(detail(&app, previous).await?));
    }
    let row = sqlx::query("SELECT assignment,version FROM cp_requests WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "Demande introuvable.".into()))?;
    let current: Assignment = serde_json::from_value(row.get("assignment"))
        .map_err(|_| bad("État de demande invalide."))?;
    if row.get::<i64, _>("version") != input.expected_version {
        return Err(conflict(
            if matches!(input.action, Action::Assign) && current.assignee.is_some() {
                "Cette demande est déjà affectée. Actualisez son détail."
            } else {
                "La demande a changé depuis votre dernière consultation. Actualisez avant de réessayer."
            },
        ));
    }
    let next = apply(&current, &actor, &input.action).map_err(conflict)?;
    sqlx::query(
        "UPDATE cp_requests SET assignment=$2,version=version+1,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(json!(next))
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        id,
        &actor,
        "transition",
        json!({"action":input.action,"before":current,"after":next}),
    )
    .await?;
    save_operation(&mut tx, &actor, input.operation_id, &fp, id).await?;
    tx.commit().await?;
    Ok(Json(detail(&app, id).await?))
}

#[derive(Deserialize, Serialize)]
struct Message {
    operation_id: Uuid,
    text: String,
}
async fn message(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<Message>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    if input.text.trim().is_empty() || input.text.len() > 8000 {
        return Err(bad("Écrivez un message de 1 à 8 000 caractères."));
    }
    let fp = fingerprint(&json!({"request":id,"message":input}));
    let mut tx = app.db.begin().await?;
    if let Some(previous) = operation(&mut tx, &actor, input.operation_id, &fp).await? {
        tx.commit().await?;
        return Ok(Json(detail(&app, previous).await?));
    }
    let row = sqlx::query("SELECT assignment FROM cp_requests WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "Demande introuvable.".into()))?;
    let current: Assignment =
        serde_json::from_value(row.get("assignment")).map_err(|_| bad("État invalide."))?;
    if current.status == Status::Archived {
        return Err(conflict(
            "Cette demande est archivée. Cette demande est archivée : ses échanges sont en lecture seule.",
        ));
    }
    event(
        &mut tx,
        id,
        &actor,
        "message",
        json!({"text":input.text.trim()}),
    )
    .await?;
    save_operation(&mut tx, &actor, input.operation_id, &fp, id).await?;
    tx.commit().await?;
    Ok(Json(detail(&app, id).await?))
}

async fn delete_prepare(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    if !chatporter_service::deletion::admin_can_delete(&actor) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Seuls les Admins et Régulateurs peuvent supprimer une demande.".into(),
        ));
    }
    let mut tx = app.db.begin().await?;
    let row = sqlx::query(&format!(
        "SELECT id,version,{REFERENCE_SQL} AS reference FROM cp_requests r WHERE r.id=$1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| Error(StatusCode::NOT_FOUND, "Demande introuvable.".into()))?;
    let challenge = Uuid::new_v4();
    sqlx::query("INSERT INTO cp_delete_challenges(challenge,actor,request_id,request_version) VALUES($1,$2,$3,$4)")
        .bind(challenge).bind(&actor.id).bind(id).bind(row.get::<i64,_>("version")).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"challenge":challenge,"reference":row.get::<String,_>("reference"),"expires_in_seconds":300}),
    ))
}
#[derive(Deserialize)]
struct DeleteConfirmed {
    challenge: Uuid,
    confirmed: bool,
}
async fn delete_confirm(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<DeleteConfirmed>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    if !chatporter_service::deletion::admin_can_delete(&actor) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Seuls les Admins et Régulateurs peuvent supprimer une demande.".into(),
        ));
    }
    if !input.confirmed {
        return Err(bad("La seconde confirmation est obligatoire."));
    }
    let mut tx = app.db.begin().await?;
    let row = sqlx::query(&format!(
        "SELECT id,version,{REFERENCE_SQL} AS reference FROM cp_requests r WHERE r.id=$1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        if sqlx::query("SELECT 1 FROM cp_deletion_audit WHERE request_id=$1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            return Ok(Json(json!({"deleted":true,"id":id})));
        }
        return Err(Error(StatusCode::NOT_FOUND, "Demande introuvable.".into()));
    };
    let valid = sqlx::query("SELECT 1 FROM cp_delete_challenges WHERE challenge=$1 AND actor=$2 AND request_id=$3 AND request_version=$4 AND expires_at>now()")
        .bind(input.challenge).bind(&actor.id).bind(id).bind(row.get::<i64,_>("version")).fetch_optional(&mut *tx).await?;
    if valid.is_none() {
        return Err(conflict(
            "Confirmation invalide, expirée ou demande modifiée. Recommencez les deux confirmations.",
        ));
    }
    sqlx::query("INSERT INTO cp_deletion_audit(request_id,reference,deleted_by) VALUES($1,$2,$3)")
        .bind(id)
        .bind(row.get::<String, _>("reference"))
        .bind(&actor.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO cp_deleted_operations(actor,operation_id,request_id) SELECT actor,operation_id,request_id FROM cp_operations WHERE request_id=$1")
        .bind(id).execute(&mut *tx).await?;
    for query in [
        "DELETE FROM cp_operations WHERE request_id=$1",
        "DELETE FROM cp_events WHERE request_id=$1",
        "DELETE FROM cp_requests WHERE id=$1",
    ] {
        sqlx::query(query).bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"deleted":true,"id":id})))
}

// The threaded Vodozemac Web build requires an isolated browser context.
async fn isolation_headers(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry("cache-control")
        .or_insert(axum::http::HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert("cross-origin-opener-policy", "same-origin".parse().unwrap());
    response.headers_mut().insert(
        "cross-origin-embedder-policy",
        "require-corp".parse().unwrap(),
    );
    response
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db_url = env::var("CHATPORTER_DATABASE_URL")?;
    let matrix = env::var("CHATPORTER_MATRIX_URL")?;
    let port: u16 = env::var("CHATPORTER_PORT")
        .unwrap_or_else(|_| "8092".into())
        .parse()?;
    if port == 8088 {
        return Err("L’instance utilisateur 8088 est exclue".into());
    }
    let db = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await?;
    // Only this isolated service's schema is migrated, never HporterChat's database.
    sqlx::migrate!("./migrations").run(&db).await?;
    let app = App {
        db,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        matrix: matrix.trim_end_matches('/').into(),
        directory_server: env::var("CHATPORTER_DIRECTORY_SERVER_NAME").ok(),
        contacts_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
    };
    support_mail::start(app.db.clone());
    support::start_cleanup(app.db.clone());
    let origin = env::var("CHATPORTER_WEB_ORIGIN")
        .unwrap_or_else(|_| "http://127.0.0.1:8090".into())
        .parse::<axum::http::HeaderValue>()?;
    let routes = Router::new()
        .route(
            "/api/health",
            get(|| async { Json(json!({"application":"ChatPorter","environment":"recette"})) }),
        )
        .route("/api/me", get(me))
        .route(
            "/api/professional-profiles/{id}",
            get(admin::professional_profile),
        )
        .route(
            "/api/admin/users/{id}/professional-profile",
            post(admin::update_professional_profile),
        )
        .route("/api/admin/access", get(admin::access))
        .route("/api/admin/users", get(admin::users))
        .route("/api/admin/users/{id}/missions", get(admin::missions))
        .route("/api/admin/roles", post(admin::role))
        .route("/api/admin/audit", get(admin::audit))
        .route("/api/admin/accounts", post(admin::account))
        .route("/api/admin/overview", get(admin::overview))
        .route("/api/contacts", get(contacts_get).post(contacts_post))
        .route("/api/directory", get(directory))
        .route("/api/staff", get(admin::staff))
        .route("/api/requests", get(list).post(create))
        .route("/api/archives", get(archives::list))
        .route("/api/activity/options", get(activity::options))
        .route("/api/activity", get(activity::report))
        .route("/api/activity/export.csv", get(activity::csv))
        .route("/api/requests/{id}", get(get_detail))
        .route("/api/requests/{id}/actions", post(mutate))
        .route("/api/requests/{id}/delete-prepare", post(delete_prepare))
        .route("/api/requests/{id}/delete-confirm", post(delete_confirm))
        .route("/api/requests/{id}/messages", post(message))
        .merge(support::routes())
        .with_state(app)
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
        .layer(
            CorsLayer::new()
                .allow_origin(origin)
                .allow_methods([axum::http::Method::GET, axum::http::Method::POST])
                .allow_headers([
                    axum::http::header::CONTENT_TYPE,
                    axum::http::header::AUTHORIZATION,
                ]),
        )
        .fallback_service(ServeDir::new(
            env::var("CHATPORTER_WEB_DIR").unwrap_or_else(|_| "../03-application/build/web".into()),
        ))
        .layer(axum::middleware::map_response(isolation_headers));
    let listen_addr: std::net::Ipv4Addr = env::var("CHATPORTER_LISTEN_ADDR")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind((listen_addr, port)).await?;
    eprintln!("ChatPorter recette : http://127.0.0.1:{port} ; aucune donnée réelle");
    axum::serve(
        listener,
        routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod form_tests {
    use super::*;
    fn data() -> TransportData {
        serde_json::from_value(json!({"last_name":"FICTIF", "first_name":"Alex", "sex":"F", "origin":"Départ", "destination":"Arrivée", "mode":"brancard", "oxygen":false,"oxygen_setting":"", "perfused":false,"equipment":"","notes":"","form_version":2,"birth_date":"29/02/2024","timing":"immediate"})).unwrap()
    }
    #[test]
    fn material_and_specimens_allow_complete_identity_without_transport_conditions() {
        let mut d = data();
        d.request_type = Some("specimen".into());
        assert!(d.validate().is_err());
        d.mode.clear();
        assert!(d.validate().is_ok());
        d.request_type = Some("equipment".into());
        assert!(d.validate().is_ok());
        d.oxygen = true;
        assert!(d.validate().is_err());
        d.oxygen = false;
        d.last_name.clear();
        assert!(d.validate().is_err());
        d.first_name.clear();
        d.sex.clear();
        d.mode.clear();
        d.birth_date.clear();
        assert!(d.validate().is_ok());
        d.request_type = Some("equipment".into());
        assert!(d.validate().is_ok());
        d.destination.clear();
        assert!(d.validate().is_err());
        d.request_type = Some("invalid".into());
        assert!(d.validate().is_err());
    }
    #[test]
    fn specimen_accepts_ordered_additional_destinations_only() {
        let mut d = data();
        d.mode.clear();
        d.request_type = Some("specimen".into());
        d.additional_destinations.push(AdditionalDestination {
            name: "Laboratoire fictif".into(),
            location: None,
        });
        d.additional_destinations.push(AdditionalDestination {
            name: "Réception fictive".into(),
            location: None,
        });
        assert!(d.validate().is_ok());
        let stored = serde_json::to_value(&d).unwrap();
        assert_eq!(
            stored["additional_destinations"][0]["name"],
            "Laboratoire fictif"
        );
        assert_eq!(
            stored["additional_destinations"][1]["name"],
            "Réception fictive"
        );
        d.request_type = Some("equipment".into());
        assert!(d.validate().is_err());
        d.request_type = Some("specimen".into());
        d.additional_destinations[0].name.clear();
        assert!(d.validate().is_err());
        d.additional_destinations[0].name = "Laboratoire fictif".into();
        d.additional_destinations[0].location = Some(json!({"id": "inconnu"}));
        assert!(d.validate().is_err());
    }
    #[test]
    fn unknown_transport_and_optional_identifiers() {
        let mut d = data();
        d.mode = "a_determiner".into();
        assert!(d.ipp.is_empty() && d.ins.is_empty());
        assert!(d.validate().is_ok());
        d.mode = "invented".into();
        assert!(d.validate().is_err());
    }
    #[test]
    fn calendar_and_scheduling() {
        let mut d = data();
        assert!(d.validate().is_ok());
        d.birth_date = "29/02/2023".into();
        assert!(d.validate().is_err());
        d.birth_date = "01/01/2999".into();
        assert!(d.validate().is_err());
        d.birth_date = "24/03/1975".into();
        d.timing = "scheduled".into();
        assert!(d.validate().is_err());
        d.appointment_date = "2026-10-13".into();
        d.appointment_time = "14:30".into();
        assert!(d.validate().is_ok());
        d.appointment_time = "25:30".into();
        assert!(d.validate().is_err());
    }
    #[test]
    fn location_integrity_and_legacy() {
        let mut d = data();
        let places: Vec<Value> =
            serde_json::from_str(include_str!("transport_locations.json")).unwrap();
        d.origin = places[0]["full_name"].as_str().unwrap().into();
        d.origin_location = Some(places[0].clone());
        assert!(d.validate().is_ok());
        d.origin_location.as_mut().unwrap()["floor"] = json!("Inventé");
        assert!(d.validate().is_err());
        d.origin_location = None;
        d.form_version = None;
        d.birth_date = String::new();
        d.timing = String::new();
        d.destination = String::new();
        assert!(d.validate().is_ok());
        let serialized = serde_json::to_value(&d).unwrap();
        assert!(serialized.get("form_version").is_none());
        assert!(serialized.get("birth_date").is_none());
        assert!(serialized.get("origin_location").is_none());
        assert_eq!(serialized.as_object().unwrap().len(), 11);
    }
}
