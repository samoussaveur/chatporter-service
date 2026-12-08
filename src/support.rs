mod attachments;
mod incidents;
mod tickets;

use super::*;
use axum::extract::ConnectInfo;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Instant,
};

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/support/access", get(access))
        .route("/api/support/options", get(incidents::options))
        .route(
            "/api/support/tickets",
            get(tickets::list_tickets).post(tickets::create_ticket),
        )
        .route("/api/support/tickets/{id}", get(tickets::ticket))
        .route("/api/support/tickets/{id}/message", post(tickets::message))
        .route("/api/support/tickets/{id}/action", post(tickets::action))
        .route("/api/support/tickets/{id}/seen", post(tickets::seen))
        .route("/api/support/tickets/{id}/similar", get(tickets::similar))
        .route("/api/support/guest", post(tickets::guest_ticket))
        .route("/api/support/guest/message", post(tickets::guest_message))
        .route("/api/support/guest/reopen", post(tickets::guest_reopen))
        .route(
            "/api/support/incidents",
            get(incidents::list).post(incidents::create),
        )
        .route("/api/support/incidents/{id}", get(incidents::detail))
        .route(
            "/api/support/incidents/{id}/action",
            post(incidents::action),
        )
        .merge(attachments::routes())
        .merge(crate::support_mail::routes())
        .layer(axum::Extension(GuestLimits::default()))
        .layer(axum::middleware::map_response(no_store))
}

pub(super) fn start_cleanup(db: PgPool) {
    attachments::start_cleanup(db);
}

pub(super) async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Clone, Default)]
pub(super) struct GuestLimits(Arc<Mutex<HashMap<IpAddr, GuestWindow>>>);

struct GuestWindow {
    since: Instant,
    creates: u16,
    reads_and_updates: u16,
    uploads: u16,
}

impl GuestLimits {
    pub(super) fn check(&self, ip: IpAddr, creating: bool) -> Result<(), Error> {
        self.check_window(ip, |window| {
            if creating {
                (&mut window.creates, 30)
            } else {
                (&mut window.reads_and_updates, 300)
            }
        })
    }

    fn check_upload(&self, ip: IpAddr) -> Result<(), Error> {
        self.check_window(ip, |window| (&mut window.uploads, 90))
    }

    fn check_window(
        &self,
        ip: IpAddr,
        budget: impl FnOnce(&mut GuestWindow) -> (&mut u16, u16),
    ) -> Result<(), Error> {
        let now = Instant::now();
        let mut limits = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if limits.len() >= 4096
            || limits
                .get(&ip)
                .is_some_and(|w| now.duration_since(w.since) >= Duration::from_secs(3600))
        {
            limits.retain(|_, w| now.duration_since(w.since) < Duration::from_secs(3600));
        }
        let limited = || {
            Error(
                StatusCode::TOO_MANY_REQUESTS,
                "Trop de tentatives de support invité. Réessayez plus tard.".into(),
            )
        };
        if limits.len() >= 4096 && !limits.contains_key(&ip) {
            return Err(limited());
        }
        let window = limits.entry(ip).or_insert(GuestWindow {
            since: now,
            creates: 0,
            reads_and_updates: 0,
            uploads: 0,
        });
        let (counter, max) = budget(window);
        if *counter >= max {
            return Err(limited());
        }
        *counter += 1;
        Ok(())
    }
}

struct SupportActor {
    account: Option<Actor>,
    guest_hash: Option<Vec<u8>>,
    admin: bool,
}

impl SupportActor {
    fn guest(hash: Vec<u8>) -> Self {
        Self {
            account: None,
            guest_hash: Some(hash),
            admin: false,
        }
    }

    fn id(&self) -> Option<&str> {
        self.account.as_ref().map(|actor| actor.id.as_str())
    }

    fn name(&self) -> &str {
        self.account
            .as_ref()
            .map_or("Demandeur invité", |actor| actor.name.as_str())
    }

    fn operation_scope(&self) -> Vec<u8> {
        match self.id() {
            Some(id) => Sha256::digest(id.as_bytes()).to_vec(),
            None => self.guest_hash.clone().expect("guest has a code hash"),
        }
    }

    fn personal(mut self, query: &ScopeQuery) -> Result<Self, Error> {
        match query.scope.as_deref() {
            Some("mine") => self.admin = false,
            Some("all") if !self.admin => return Err(forbidden()),
            Some("all") | None => {}
            Some(_) => return Err(bad("Périmètre de support invalide.")),
        };
        Ok(self)
    }
}

#[derive(Default, Deserialize)]
struct ScopeQuery {
    scope: Option<String>,
}

async fn connected(app: &App, headers: &HeaderMap) -> Result<SupportActor, Error> {
    let account = identity(app, headers).await?;
    let domain = account.id.split_once(':').map(|(_, domain)| domain);
    let is_local = app
        .directory_server
        .as_deref()
        .is_none_or(|server| Some(server) == domain);
    if !is_local {
        return Err(forbidden());
    }
    let admin = account.role == "admin" && app.directory_server.is_some();
    Ok(SupportActor {
        account: Some(account),
        guest_hash: None,
        admin,
    })
}

async fn administrator(app: &App, headers: &HeaderMap) -> Result<SupportActor, Error> {
    let actor = connected(app, headers).await?;
    if !actor.admin {
        return Err(forbidden());
    }
    Ok(actor)
}

async fn access(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?;
    Ok(Json(json!({"admin":actor.admin,"id":actor.id()})))
}

fn forbidden() -> Error {
    Error(
        StatusCode::FORBIDDEN,
        "Cette action est réservée au support.".into(),
    )
}

fn not_found() -> Error {
    Error(
        StatusCode::NOT_FOUND,
        "Ticket ou code de suivi introuvable.".into(),
    )
}

fn text<'a>(input: Option<&'a str>, max: usize, error: &str) -> Result<&'a str, Error> {
    let value = input.unwrap_or("").trim();
    if value.is_empty() || value.chars().count() > max || value.contains('\0') {
        return Err(bad(error));
    }
    Ok(value)
}

fn optional_text(input: Option<&str>, max: usize) -> Result<Option<&str>, Error> {
    match input.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => text(Some(value), max, "Le texte dépasse la longueur autorisée.").map(Some),
        None => Ok(None),
    }
}

fn impact(value: &str) -> bool {
    matches!(value, "continue" | "blocked" | "multiple")
}

fn priority(value: &str) -> bool {
    matches!(value, "normal" | "high" | "critical")
}

fn area(value: &str) -> bool {
    matches!(
        value,
        "login"
            | "messaging"
            | "transport"
            | "admin"
            | "other"
            | "contacts"
            | "activity"
            | "settings"
    )
}

fn status(value: &str) -> bool {
    matches!(
        value,
        "waiting" | "in_progress" | "instruction" | "archived"
    )
}

fn fingerprint(value: Value) -> Vec<u8> {
    Sha256::digest(value.to_string().as_bytes()).to_vec()
}

struct Operation {
    scope: Vec<u8>,
    id: Uuid,
    fingerprint: Vec<u8>,
}

impl Operation {
    fn new(actor: &SupportActor, id: Uuid, payload: Value) -> Self {
        Self {
            scope: actor.operation_scope(),
            id,
            fingerprint: fingerprint(payload),
        }
    }

    async fn lookup(&self, tx: &mut Transaction<'_, Postgres>) -> Result<Option<Uuid>, Error> {
        let key = format!("{:x}-{}", Sha256::digest(&self.scope), self.id);
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut **tx)
            .await?;
        let prior = sqlx::query_as::<_, (Vec<u8>, Uuid)>(
            "SELECT fingerprint,target FROM cp_support_operations WHERE actor_hash=$1 AND operation_id=$2",
        )
        .bind(&self.scope).bind(self.id).fetch_optional(&mut **tx).await?;
        match prior {
            Some((prior, target)) if prior == self.fingerprint => Ok(Some(target)),
            Some(_) => Err(conflict(
                "Ce numéro d’envoi a déjà été utilisé pour une autre action.",
            )),
            None => Ok(None),
        }
    }

    async fn finish(&self, tx: &mut Transaction<'_, Postgres>, target: Uuid) -> Result<(), Error> {
        sqlx::query("INSERT INTO cp_support_operations(actor_hash,operation_id,fingerprint,target) VALUES($1,$2,$3,$4)")
            .bind(&self.scope).bind(self.id).bind(&self.fingerprint).bind(target)
            .execute(&mut **tx).await?;
        Ok(())
    }
}

async fn local_admin(
    app: &App,
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
) -> Result<bool, Error> {
    if id.split_once(':').map(|(_, server)| server) != app.directory_server.as_deref() {
        return Ok(false);
    }
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM cp_users WHERE mxid=$1 AND role='admin')")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_limits_separate_creation_from_follow_up_and_per_peer() {
        let limiter = GuestLimits::default();
        let ip = "127.0.0.1".parse().unwrap();
        for _ in 0..30 {
            assert!(limiter.check(ip, true).is_ok());
        }
        assert!(matches!(
            limiter.check(ip, true),
            Err(Error(StatusCode::TOO_MANY_REQUESTS, _))
        ));
        assert!(limiter.check(ip, false).is_ok());
        assert!(limiter.check("127.0.0.2".parse().unwrap(), true).is_ok());
    }
}
