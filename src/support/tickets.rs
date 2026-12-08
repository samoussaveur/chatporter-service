use super::*;
use axum::Extension;
use chrono::{DateTime, NaiveDate, Utc};

const PUBLIC_TICKET: &str = "
    to_jsonb(t) - ARRAY['owner','guest_hash','email','assignee','incident_id','priority','attention','requester_seen_at']
    || jsonb_build_object(
        'requester_attention', t.status='instruction' AND t.wait_reason='requester' AND NOT t.attention,
        'unread_update', t.requester_update_at IS NOT NULL
          AND (t.requester_seen_at IS NULL OR t.requester_seen_at < t.requester_update_at))
";
const ADMIN_FIELDS: &str = "
    jsonb_build_object('assignee',t.assignee,'assignee_name',a.name,
        'owner_name',COALESCE(o.name,'Demandeur invité'),'email',t.email,
        'incident_id',t.incident_id,'priority',t.priority,'attention',t.attention)
";
const JOIN_NAMES: &str = "
    LEFT JOIN cp_users a ON a.mxid=t.assignee
    LEFT JOIN cp_users o ON o.mxid=t.owner
";

pub(super) fn projection(admin: bool) -> String {
    if admin {
        format!("{PUBLIC_TICKET} || {ADMIN_FIELDS}")
    } else {
        PUBLIC_TICKET.into()
    }
}

#[derive(Deserialize)]
pub(in crate::support) struct ListQuery {
    scope: Option<String>,
    state: Option<String>,
    assignment: Option<String>,
    impact: Option<String>,
    area: Option<String>,
    q: Option<String>,
    attention: Option<bool>,
    triage: Option<bool>,
    offset: Option<i64>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
}

pub(super) async fn list_tickets(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?.personal(&ScopeQuery {
        scope: query.scope.clone(),
    })?;
    let admin = actor.admin && query.scope.as_deref() == Some("all");
    let search = query.q.as_deref().unwrap_or("").trim();
    if search.chars().count() > 120
        || search.contains('\0')
        || query
            .state
            .as_deref()
            .is_some_and(|s| s != "active" && !status(s))
        || query
            .assignment
            .as_deref()
            .is_some_and(|s| !matches!(s, "mine" | "unassigned"))
        || query.impact.as_deref().is_some_and(|s| !impact(s))
        || query.area.as_deref().is_some_and(|s| !area(s))
        || matches!((query.from, query.to), (Some(from), Some(to)) if from > to)
    {
        return Err(bad("Critères de recherche du support invalides."));
    }
    let assignment = if admin {
        query.assignment.as_deref()
    } else {
        None
    };
    let attention = query.attention.unwrap_or(false);
    let list_query = format!("
        WITH filtered AS (
            SELECT t.*, (({}) - ARRAY['description','steps','email']) AS item
            FROM cp_support_tickets t {JOIN_NAMES}
            WHERE ($1 OR t.owner=$2)
              AND ($3::text IS NULL OR ($3='mine' AND t.assignee=$2) OR ($3='unassigned' AND t.assignee IS NULL))
              AND ($4::text IS NULL OR t.impact=$4)
              AND ($5::text IS NULL OR t.area=$5)
              AND (strpos(lower(t.title),lower($6))>0 OR strpos(lower(t.reference),lower($6))>0 OR $6='')
              AND (NOT $7 OR CASE WHEN $1 THEN t.attention ELSE t.status='instruction' AND t.wait_reason='requester' AND NOT t.attention END)
              AND (NOT $12 OR (t.status<>'archived' AND (t.status='waiting' OR t.attention OR t.priority<>'normal' OR t.impact IN ('blocked','multiple'))) OR t.requested_reopen)
              AND ($8::date IS NULL OR (COALESCE(t.archived_at,t.created_at) AT TIME ZONE 'Europe/Paris')::date >= $8)
              AND ($9::date IS NULL OR (COALESCE(t.archived_at,t.created_at) AT TIME ZONE 'Europe/Paris')::date <= $9)
        ), page AS (
            SELECT item FROM filtered
            WHERE $10::text IS NULL OR status=$10 OR ($10='active' AND status<>'archived')
            ORDER BY
                (CASE WHEN $1 THEN attention ELSE status='instruction' AND wait_reason='requester' AND NOT attention END) DESC,
                (CASE WHEN $1 THEN CASE priority WHEN 'critical' THEN 2 WHEN 'high' THEN 1 ELSE 0 END ELSE 0 END) DESC,
                (NOT $1 AND requester_update_at IS NOT NULL
                    AND (requester_seen_at IS NULL OR requester_seen_at < requester_update_at)) DESC,
                updated_at DESC,id DESC
            LIMIT 51 OFFSET $11
        )
        SELECT jsonb_build_object(
            'items', COALESCE((SELECT jsonb_agg(item) FROM page),'[]'::jsonb),
            'counts',jsonb_build_object(
                'waiting',count(*) FILTER (WHERE status='waiting'),
                'in_progress',count(*) FILTER (WHERE status='in_progress'),
                'instruction',count(*) FILTER (WHERE status='instruction'),
                'archived',count(*) FILTER (WHERE status='archived')
            )
        ) FROM filtered", projection(admin));
    let mut result: Value = sqlx::query_scalar(&list_query)
        .bind(admin)
        .bind(actor.id())
        .bind(assignment)
        .bind(query.impact)
        .bind(query.area)
        .bind(search)
        .bind(attention)
        .bind(query.from)
        .bind(query.to)
        .bind(query.state)
        .bind(query.offset.unwrap_or(0).clamp(0, 100_000))
        .bind(admin && query.triage.unwrap_or(false))
        .fetch_one(&app.db)
        .await?;
    let items = result["items"]
        .as_array_mut()
        .expect("query returns an array");
    let more = items.len() > 50;
    items.truncate(50);
    result["more"] = json!(more);
    Ok(Json(result))
}

#[derive(Serialize, Deserialize)]
pub(super) struct NewTicket {
    operation_id: Uuid,
    kind: String,
    area: String,
    title: String,
    description: String,
    impact: Option<String>,
    steps: Option<String>,
    email: Option<String>,
    code: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachment_ids: Vec<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    staging_key: Option<Uuid>,
}

fn guest_hash(code: Uuid) -> Result<Vec<u8>, Error> {
    if code.get_version_num() != 4 || code.get_variant() != uuid::Variant::RFC4122 {
        return Err(not_found());
    }
    Ok(Sha256::digest(code.as_bytes()).to_vec())
}

fn email(value: Option<&str>) -> Result<Option<&str>, Error> {
    let value = optional_text(value, 254)?;
    if value.is_some_and(|mail| !crate::support_mail::valid_address(mail)) {
        return Err(bad("L’adresse e-mail facultative n’est pas valide."));
    }
    Ok(value)
}

pub(super) async fn create_ticket(
    State(app): State<App>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<NewTicket>,
) -> Result<Json<Value>, Error> {
    if !matches!(input.kind.as_str(), "help" | "issue")
        || !area(&input.area)
        || input.impact.as_deref().is_some_and(|value| !impact(value))
    {
        return Err(bad("Type, fonction ou impact invalide."));
    }
    let title = text(
        Some(&input.title),
        120,
        "Renseignez un titre de 120 caractères maximum.",
    )?;
    let description = text(
        Some(&input.description),
        4000,
        "Renseignez une description de 4 000 caractères maximum.",
    )?;
    let steps = optional_text(input.steps.as_deref(), 2500)?;
    let email = email(input.email.as_deref())?;
    let actor = if headers.contains_key("authorization") {
        connected(&app, &headers).await?.personal(&ScopeQuery {
            scope: Some("mine".into()),
        })?
    } else {
        limits.check(peer.ip(), true)?;
        let code = input
            .code
            .ok_or_else(|| bad("Un code privé doit accompagner le signalement invité."))?;
        SupportActor::guest(guest_hash(code).map_err(|_| bad("Le code privé est invalide."))?)
    };
    let operation = Operation::new(&actor, input.operation_id, json!(["create_ticket", input]));
    let mut tx = app.db.begin().await?;
    let id = match operation.lookup(&mut tx).await? {
        Some(id) => id,
        None => {
            let id = Uuid::new_v4();
            let number: i64 = sqlx::query_scalar("SELECT nextval('cp_support_reference_seq')")
                .fetch_one(&mut *tx)
                .await?;
            let reference = format!("SUP-{number:06}");
            let inserted = sqlx::query(
                "INSERT INTO cp_support_tickets(id,reference,owner,guest_hash,email,kind,area,title,description,impact,steps)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
                 ON CONFLICT(guest_hash) DO NOTHING",
            )
            .bind(id).bind(reference).bind(actor.id()).bind(&actor.guest_hash).bind(email)
            .bind(input.kind).bind(input.area).bind(title).bind(description).bind(input.impact).bind(steps)
            .execute(&mut *tx).await?;
            if inserted.rows_affected() != 1 {
                return Err(conflict("Ce code de suivi est déjà associé à un ticket."));
            }
            attachments::attach(
                &mut tx,
                id,
                &actor,
                &input.attachment_ids,
                input.staging_key,
            )
            .await?;
            history(&mut tx, &actor, id, "create", None, false).await?;
            operation.finish(&mut tx, id).await?;
            id
        }
    };
    tx.commit().await?;
    let mut data = detail_for(&app.db, &actor, id).await?;
    Ok(Json(json!({"ticket": data["ticket"].take()})))
}

#[derive(Deserialize)]
pub(super) struct GuestCredentials {
    reference: String,
    code: Uuid,
}

pub(super) async fn guest_access(
    app: &App,
    limits: &GuestLimits,
    peer: SocketAddr,
    credentials: GuestCredentials,
) -> Result<(SupportActor, Uuid), Error> {
    limits.check(peer.ip(), false)?;
    let hash = guest_hash(credentials.code)?;
    let reference = credentials.reference.trim().to_ascii_uppercase();
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM cp_support_tickets WHERE reference=$1 AND guest_hash=$2",
    )
    .bind(reference)
    .bind(&hash)
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(not_found)?;
    Ok((SupportActor::guest(hash), id))
}

pub(super) async fn guest_ticket(
    State(app): State<App>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(credentials): Json<GuestCredentials>,
) -> Result<Json<Value>, Error> {
    let (actor, id) = guest_access(&app, &limits, peer, credentials).await?;
    Ok(Json(detail_for(&app.db, &actor, id).await?))
}

pub(super) async fn ticket(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?.personal(&query)?;
    Ok(Json(detail_for(&app.db, &actor, id).await?))
}

#[derive(Deserialize)]
pub(in crate::support) struct Seen {
    update_at: DateTime<Utc>,
}

pub(super) async fn seen(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<Seen>,
) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?;
    let result = sqlx::query(
        "UPDATE cp_support_tickets
         SET requester_seen_at = greatest(requester_seen_at, least(requester_update_at, $3))
         WHERE id = $1 AND owner = $2",
    )
    .bind(id)
    .bind(actor.id())
    .bind(input.update_at)
    .execute(&app.db)
    .await?;
    if result.rows_affected() == 0 {
        return Err(not_found());
    }
    Ok(Json(json!({"seen":true})))
}

async fn detail_for(db: &PgPool, actor: &SupportActor, id: Uuid) -> Result<Value, Error> {
    let mut fields = projection(actor.admin);
    if actor.admin {
        fields.push_str(
            " || jsonb_build_object('email_delivery_failed', COALESCE((
            SELECT q.failed_at IS NOT NULL FROM cp_support_mail_queue q
            WHERE q.ticket_id=t.id AND q.created_at > now() - interval '1 day'
            ORDER BY q.created_at DESC LIMIT 1
        ),false))",
        );
    }
    let detail_query = format!(
        "
        SELECT jsonb_build_object('ticket', ({}),
            'messages', COALESCE((
                SELECT jsonb_agg(jsonb_build_object('text',m.text,'author',
                    CASE WHEN NOT $2 AND m.admin_reply THEN 'Support ChatPorter' ELSE m.author END,
                    'created_at',m.created_at,'internal',m.internal) ORDER BY m.id)
                FROM cp_support_messages m WHERE m.ticket_id=t.id AND ($2 OR NOT m.internal)
            ),'[]'::jsonb),
            'history', COALESCE((
                SELECT jsonb_agg(jsonb_build_object('action',h.action,'author',
                    CASE WHEN NOT $2 AND h.action NOT IN ('create','request_reopen')
                        THEN 'Support ChatPorter' ELSE h.author END,
                    'created_at',h.created_at,'text',h.text) ORDER BY h.id)
                FROM cp_support_ticket_history h WHERE h.ticket_id=t.id AND ($2 OR NOT h.internal)
            ),'[]'::jsonb),
            'attachments', COALESCE((
                SELECT jsonb_agg(jsonb_build_object('id',a.id,'width',a.width,'height',a.height)
                    ORDER BY a.position)
                FROM cp_support_attachments a WHERE a.ticket_id=t.id AND a.removed_at IS NULL
            ),'[]'::jsonb))
        FROM cp_support_tickets t {JOIN_NAMES}
        WHERE t.id=$1 AND ($2 OR t.owner=$3 OR t.guest_hash=$4)
    ",
        fields
    );
    let mut result: Value = sqlx::query_scalar(&detail_query)
        .bind(id)
        .bind(actor.admin)
        .bind(actor.id())
        .bind(&actor.guest_hash)
        .fetch_optional(db)
        .await?
        .ok_or_else(not_found)?;
    if actor.guest_hash.is_some() {
        crate::support_mail::add_status(db, &mut result["ticket"]).await?;
    }
    Ok(result)
}

#[derive(Serialize, Deserialize)]
pub(super) struct MessageInput {
    operation_id: Uuid,
    text: String,
    #[serde(default)]
    internal: bool,
}

#[derive(Deserialize)]
pub(super) struct GuestMessageInput {
    #[serde(flatten)]
    credentials: GuestCredentials,
    operation_id: Uuid,
    text: String,
}

pub(super) async fn message(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<ScopeQuery>,
    Json(input): Json<MessageInput>,
) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?.personal(&query)?;
    write_message(&app, &actor, id, input).await
}

pub(super) async fn guest_message(
    State(app): State<App>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<GuestMessageInput>,
) -> Result<Json<Value>, Error> {
    let (actor, id) = guest_access(&app, &limits, peer, input.credentials).await?;
    write_message(
        &app,
        &actor,
        id,
        MessageInput {
            operation_id: input.operation_id,
            text: input.text,
            internal: false,
        },
    )
    .await
}

async fn write_message(
    app: &App,
    actor: &SupportActor,
    id: Uuid,
    input: MessageInput,
) -> Result<Json<Value>, Error> {
    if input.internal && !actor.admin {
        return Err(forbidden());
    }
    let content = text(
        Some(&input.text),
        4000,
        "Renseignez un message de 4 000 caractères maximum.",
    )?;
    let operation = Operation::new(
        actor,
        input.operation_id,
        json!(["message", id, actor.admin, input]),
    );
    let mut tx = app.db.begin().await?;
    let prior = operation.lookup(&mut tx).await?;
    let mut ticket = locked(&mut tx, actor, id).await?;
    if prior.is_none() {
        if ticket.status == "archived" {
            return Err(conflict("Ce ticket archivé est en lecture seule."));
        }
        insert_message(&mut tx, actor, id, content, input.internal).await?;
        if !input.internal {
            if !actor.admin {
                ticket.attention = true;
            } else if ticket.status != "instruction" {
                ticket.attention = false;
            }
        }
        save(&mut tx, &ticket).await?;
        operation.finish(&mut tx, id).await?;
    }
    tx.commit().await?;
    Ok(Json(detail_for(&app.db, actor, id).await?))
}

pub(super) async fn guest_reopen(
    State(app): State<App>,
    Extension(limits): Extension<GuestLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<GuestMessageInput>,
) -> Result<Json<Value>, Error> {
    let (actor, id) = guest_access(&app, &limits, peer, input.credentials).await?;
    request_reopen(&app, &actor, id, input.operation_id, None, &input.text).await
}

async fn request_reopen(
    app: &App,
    actor: &SupportActor,
    id: Uuid,
    operation_id: Uuid,
    version: Option<i64>,
    reason: &str,
) -> Result<Json<Value>, Error> {
    let reason = text(
        Some(reason),
        4000,
        "Le motif de réouverture est obligatoire.",
    )?;
    let operation = Operation::new(
        actor,
        operation_id,
        json!(["request_reopen", id, version, reason]),
    );
    let mut tx = app.db.begin().await?;
    let prior = operation.lookup(&mut tx).await?;
    let mut item = locked(&mut tx, actor, id).await?;
    if prior.is_none() {
        if item.status != "archived" || item.requested_reopen {
            return Err(conflict(
                "Ce ticket ne peut pas faire l’objet d’une nouvelle demande de réouverture.",
            ));
        }
        if version.is_some_and(|version| version != item.version) {
            return Err(stale());
        }
        item.requested_reopen = true;
        item.attention = true;
        save(&mut tx, &item).await?;
        history(&mut tx, actor, id, "request_reopen", Some(reason), false).await?;
        operation.finish(&mut tx, id).await?;
    }
    tx.commit().await?;
    Ok(Json(detail_for(&app.db, actor, id).await?))
}

#[derive(sqlx::FromRow)]
pub(super) struct TicketState {
    id: Uuid,
    status: String,
    assignee: Option<String>,
    wait_reason: Option<String>,
    attention: bool,
    requested_reopen: bool,
    priority: String,
    incident_id: Option<Uuid>,
    version: i64,
    archived_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub(super) async fn locked(
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    id: Uuid,
) -> Result<TicketState, Error> {
    sqlx::query_as(
        "SELECT id,status,assignee,wait_reason,attention,requested_reopen,priority,incident_id,version,archived_at
         FROM cp_support_tickets WHERE id=$1 AND ($2 OR owner=$3 OR guest_hash=$4) FOR UPDATE",
    ).bind(id).bind(actor.admin).bind(actor.id()).bind(&actor.guest_hash)
        .fetch_optional(&mut **tx).await?.ok_or_else(not_found)
}

pub(super) async fn save(
    tx: &mut Transaction<'_, Postgres>,
    item: &TicketState,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE cp_support_tickets SET
        status=$2,assignee=$3,wait_reason=$4,attention=$5,requested_reopen=$6,priority=$7,
        incident_id=$8,archived_at=$9,updated_at=now(),version=version+1 WHERE id=$1",
    )
    .bind(item.id)
    .bind(&item.status)
    .bind(&item.assignee)
    .bind(&item.wait_reason)
    .bind(item.attention)
    .bind(item.requested_reopen)
    .bind(&item.priority)
    .bind(item.incident_id)
    .bind(item.archived_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn history(
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    id: Uuid,
    action: &str,
    text: Option<&str>,
    internal: bool,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO cp_support_ticket_history(ticket_id,actor_id,author,action,text,internal) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(actor.id()).bind(actor.name()).bind(action).bind(text).bind(internal)
        .execute(&mut **tx).await?;
    Ok(())
}

pub(super) async fn insert_message(
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    id: Uuid,
    text: &str,
    internal: bool,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO cp_support_messages(ticket_id,actor_id,author,admin_reply,text,internal) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(actor.id()).bind(actor.name()).bind(actor.admin).bind(text).bind(internal)
        .execute(&mut **tx).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) struct ActionInput {
    operation_id: Uuid,
    version: i64,
    action: String,
    text: Option<String>,
    #[serde(alias = "assignee_id")]
    assignee: Option<String>,
    reason: Option<String>,
    priority: Option<String>,
    incident_id: Option<Uuid>,
}

pub(super) async fn action(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<ScopeQuery>,
    Json(input): Json<ActionInput>,
) -> Result<Json<Value>, Error> {
    let actor = connected(&app, &headers).await?.personal(&query)?;
    if input.action == "request_reopen" {
        let actor = actor.personal(&ScopeQuery {
            scope: Some("mine".into()),
        })?;
        return request_reopen(
            &app,
            &actor,
            id,
            input.operation_id,
            Some(input.version),
            input.text.as_deref().unwrap_or(""),
        )
        .await;
    }
    if !actor.admin {
        return Err(forbidden());
    }
    let operation = Operation::new(&actor, input.operation_id, json!(["action", id, input]));
    let mut tx = app.db.begin().await?;
    let prior = operation.lookup(&mut tx).await?;
    // Take the incident lock before the ticket, as do bulk incident mutations.
    if prior.is_none() && input.action == "link_incident" {
        let target = input
            .incident_id
            .ok_or_else(|| bad("Choisissez un incident."))?;
        let open: Option<String> =
            sqlx::query_scalar("SELECT status FROM cp_support_incidents WHERE id=$1 FOR SHARE")
                .bind(target)
                .fetch_optional(&mut *tx)
                .await?;
        if open.as_deref() != Some("open") {
            return Err(conflict("Cet incident n’est plus ouvert."));
        }
    }
    let mut item = locked(&mut tx, &actor, id).await?;
    if prior.is_none() {
        if input.version != item.version {
            return Err(stale());
        }
        let event = transition(&app, &mut tx, &actor, &mut item, &input).await?;
        save(&mut tx, &item).await?;
        history(
            &mut tx,
            &actor,
            id,
            &input.action,
            event.note.as_deref(),
            event.internal,
        )
        .await?;
        operation.finish(&mut tx, id).await?;
    }
    tx.commit().await?;
    Ok(Json(detail_for(&app.db, &actor, id).await?))
}

fn stale() -> Error {
    conflict("Le ticket a changé. Actualisez-le avant de réessayer.")
}

struct Event {
    note: Option<String>,
    internal: bool,
}

async fn transition(
    app: &App,
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    item: &mut TicketState,
    input: &ActionInput,
) -> Result<Event, Error> {
    let assigned_to_actor = item.assignee.as_deref() == actor.id();
    let mut event = Event {
        note: None,
        internal: false,
    };
    match input.action.as_str() {
        "assign" if item.status != "archived" => {
            let target = input
                .assignee
                .as_deref()
                .or(actor.id())
                .expect("administrator has account");
            if target == actor.id().unwrap_or_default()
                && item.assignee.is_some()
                && !assigned_to_actor
                && input.assignee.is_none()
            {
                return Err(conflict(
                    "Le ticket est déjà affecté. Utilisez la réaffectation explicite.",
                ));
            }
            if !local_admin(app, tx, target).await? {
                return Err(bad(
                    "Le responsable doit être un administrateur de l’établissement.",
                ));
            }
            item.assignee = Some(target.to_owned());
            if item.status == "waiting" {
                item.status = "in_progress".into();
            }
            event.note = Some(target.to_owned());
            event.internal = true;
        }
        "unassign" if assigned_to_actor => {
            item.status = "waiting".into();
            item.assignee = None;
            item.wait_reason = None;
            item.attention = false;
        }
        "wait" if item.status == "in_progress" && assigned_to_actor => {
            let reason = input
                .reason
                .as_deref()
                .filter(|reason| matches!(*reason, "requester" | "internal"))
                .ok_or_else(|| bad("Indiquez qui doit répondre."))?;
            let content = text(
                input.text.as_deref(),
                4000,
                "Précisez le motif de l’attente.",
            )?;
            insert_message(tx, actor, item.id, content, reason == "internal").await?;
            item.status = "instruction".into();
            item.wait_reason = Some(reason.into());
            item.attention = false;
        }
        "resume" if item.status == "instruction" && assigned_to_actor => {
            item.status = "in_progress".into();
            item.wait_reason = None;
            item.attention = false;
        }
        "archive" => {
            let content = text(
                input.text.as_deref(),
                4000,
                "Renseignez la réponse de résolution.",
            )?;
            archive(tx, actor, item, content).await?;
        }
        "reopen" if item.status == "archived" => {
            item.status = "waiting".into();
            item.archived_at = None;
            item.requested_reopen = false;
            item.attention = false;
        }
        "priority" if item.status != "archived" => {
            let value = input
                .priority
                .as_deref()
                .filter(|value| priority(value))
                .ok_or_else(|| bad("Choisissez une priorité valide."))?;
            let reason = optional_text(input.text.as_deref(), 4000)?;
            item.priority = value.into();
            event.note =
                Some(reason.map_or(value.to_owned(), |reason| format!("{value} · {reason}")));
            event.internal = true;
        }
        "link_incident" => {
            item.incident_id = input.incident_id;
            event.note = input.incident_id.map(|id| id.to_string());
            event.internal = true;
        }
        "unlink_incident" if item.incident_id.is_some() => {
            event.note = item.incident_id.take().map(|id| id.to_string());
            event.internal = true;
        }
        _ => {
            return Err(conflict(
                "L’action n’est pas disponible pour ce ticket ou son affectation.",
            ));
        }
    }
    Ok(event)
}

pub(super) async fn archive(
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    item: &mut TicketState,
    content: &str,
) -> Result<(), Error> {
    if item.status == "archived"
        || item
            .assignee
            .as_deref()
            .is_some_and(|assigned| Some(assigned) != actor.id())
    {
        return Err(conflict(
            "Seul le responsable peut clôturer un ticket affecté et actif.",
        ));
    }
    insert_message(tx, actor, item.id, content, false).await?;
    item.status = "archived".into();
    item.assignee = None;
    item.wait_reason = None;
    item.attention = false;
    item.requested_reopen = false;
    item.archived_at = Some(chrono::Utc::now());
    Ok(())
}

pub(super) fn belongs_to(item: &TicketState, incident: Uuid) -> bool {
    item.incident_id == Some(incident) && item.status != "archived"
}

pub(super) async fn similar(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    administrator(&app, &headers).await?;
    let present: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM cp_support_tickets WHERE id=$1)")
            .bind(id)
            .fetch_one(&app.db)
            .await?;
    if !present {
        return Err(not_found());
    }
    let sql = format!("
        SELECT ({}) FROM cp_support_tickets t {JOIN_NAMES}
        JOIN cp_support_tickets source ON source.id=$1 AND source.area=t.area
        WHERE t.id<>$1 AND t.kind='issue' AND source.kind='issue' AND t.status<>'archived'
          AND abs(extract(epoch FROM t.created_at-source.created_at)) <= 14*86400
          AND EXISTS (
             SELECT 1 FROM regexp_split_to_table(lower(source.title), '[^[:alnum:]]+') word
             WHERE length(word)>=4 AND word=ANY(regexp_split_to_array(lower(t.title),'[^[:alnum:]]+'))
          )
        ORDER BY t.updated_at DESC, t.id DESC LIMIT 10", projection(true));
    let items: Vec<Value> = sqlx::query_scalar(&sql).bind(id).fetch_all(&app.db).await?;
    Ok(Json(json!({"items":items})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_inputs_validate_without_an_email() {
        assert_eq!(email(None).ok(), Some(None));
        assert_eq!(email(Some(" ")).ok(), Some(None));
        assert!(email(Some("invalide")).is_err());
        assert!(email(Some("nom@example.test\nBcc: other@example.test")).is_err());
        let code = Uuid::new_v4();
        let hash = guest_hash(code).ok().unwrap();
        assert_eq!(hash.len(), 32);
        assert_eq!(guest_hash(code).ok(), Some(hash));
        assert!(guest_hash(Uuid::nil()).is_err());
    }
}
