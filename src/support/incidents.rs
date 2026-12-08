use super::tickets;
use super::*;

pub(super) async fn options(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    administrator(&app, &headers).await?;
    let admins: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',mxid,'name',name) FROM cp_users
         WHERE role='admin' AND substr(mxid,strpos(mxid,':')+1)=$1 ORDER BY lower(name),mxid",
    )
    .bind(&app.directory_server)
    .fetch_all(&app.db)
    .await?;
    let incidents: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'title',title,'status',status) FROM cp_support_incidents
         WHERE status='open' ORDER BY updated_at DESC,id DESC",
    )
    .fetch_all(&app.db)
    .await?;
    Ok(Json(json!({"admins":admins,"incidents":incidents})))
}

pub(super) async fn list(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, Error> {
    administrator(&app, &headers).await?;
    let items: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(i) || jsonb_build_object('ticket_count',
              (SELECT count(*) FROM cp_support_tickets t WHERE t.incident_id=i.id))
         FROM cp_support_incidents i ORDER BY (i.status='open') DESC,i.updated_at DESC,i.id DESC LIMIT 200",
    ).fetch_all(&app.db).await?;
    Ok(Json(json!({"items":items})))
}

#[derive(Serialize, Deserialize)]
pub(super) struct NewIncident {
    operation_id: Uuid,
    title: String,
    description: String,
}

pub(super) async fn create(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<NewIncident>,
) -> Result<Json<Value>, Error> {
    let actor = administrator(&app, &headers).await?;
    let title = text(
        Some(&input.title),
        120,
        "Renseignez le titre de l’incident.",
    )?;
    let description = text(
        Some(&input.description),
        4000,
        "Renseignez la description de l’incident.",
    )?;
    let operation = Operation::new(
        &actor,
        input.operation_id,
        json!(["create_incident", input]),
    );
    let mut tx = app.db.begin().await?;
    let id = match operation.lookup(&mut tx).await? {
        Some(id) => id,
        None => {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO cp_support_incidents(id,title,description,owner) VALUES($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(title)
            .bind(description)
            .bind(actor.id())
            .execute(&mut *tx)
            .await?;
            history(&mut tx, &actor, id, "create", description).await?;
            operation.finish(&mut tx, id).await?;
            id
        }
    };
    tx.commit().await?;
    let mut result = read_detail(&app.db, id).await?;
    Ok(Json(json!({"incident":result["incident"].take()})))
}

async fn read_detail(db: &PgPool, id: Uuid) -> Result<Value, Error> {
    let sql=format!("
        SELECT jsonb_build_object(
            'incident',to_jsonb(i) || jsonb_build_object('owner_name',u.name),
            'tickets',COALESCE((
                SELECT jsonb_agg(({}) ORDER BY t.updated_at DESC,t.id)
                FROM cp_support_tickets t
                LEFT JOIN cp_users a ON a.mxid=t.assignee
                LEFT JOIN cp_users o ON o.mxid=t.owner
                WHERE t.incident_id=i.id
            ),'[]'::jsonb),
            'history',COALESCE((
                SELECT jsonb_agg(jsonb_build_object('action',h.action,'text',h.text,'author',h.author,
                    'created_at',h.created_at) ORDER BY h.id)
                FROM cp_support_incident_history h WHERE h.incident_id=i.id
            ),'[]'::jsonb)
        ) FROM cp_support_incidents i JOIN cp_users u ON u.mxid=i.owner WHERE i.id=$1
    ",tickets::projection(true));
    sqlx::query_scalar(&sql)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(not_found)
}

pub(super) async fn detail(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    administrator(&app, &headers).await?;
    Ok(Json(read_detail(&app.db, id).await?))
}

#[derive(Serialize, Deserialize)]
pub(super) struct IncidentAction {
    operation_id: Uuid,
    action: String,
    text: String,
    ticket_ids: Option<Vec<Uuid>>,
    title: Option<String>,
    description: Option<String>,
    impact: Option<String>,
    #[serde(alias = "owner_id")]
    owner: Option<String>,
}

pub(super) async fn action(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(mut input): Json<IncidentAction>,
) -> Result<Json<Value>, Error> {
    let actor = administrator(&app, &headers).await?;
    let ids = input.ticket_ids.get_or_insert_with(Vec::new);
    if ids.len() > 100 {
        return Err(bad("Choisissez au plus cent tickets pour cette action."));
    }
    ids.sort_unstable();
    ids.dedup();
    let ids = input.ticket_ids.as_deref().unwrap_or_default();
    let content = text(
        Some(&input.text),
        4000,
        "Renseignez le message à enregistrer.",
    )?;
    let operation = Operation::new(
        &actor,
        input.operation_id,
        json!(["incident_action", id, input]),
    );
    let mut tx = app.db.begin().await?;
    if operation.lookup(&mut tx).await?.is_none() {
        let status: String =
            sqlx::query_scalar("SELECT status FROM cp_support_incidents WHERE id=$1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(not_found)?;
        if status != "open" {
            return Err(conflict("Cet incident est archivé."));
        }
        let note = match input.action.as_str() {
            "update" if ids.is_empty() => {
                let title = optional_text(input.title.as_deref(), 120)?;
                let description = optional_text(input.description.as_deref(), 4000)?;
                if let Some(value) = input.impact.as_deref()
                    && !impact(value)
                {
                    return Err(bad("Indiquez un impact valide."));
                }
                if let Some(owner) = input.owner.as_deref()
                    && !local_admin(&app, &mut tx, owner).await?
                {
                    return Err(bad(
                        "Le responsable doit être un administrateur de l’établissement.",
                    ));
                }
                sqlx::query(
                    "UPDATE cp_support_incidents SET title=COALESCE($2,title),
                    description=COALESCE($3,description),owner=COALESCE($4,owner),
                    impact=COALESCE($5,impact),updated_at=now() WHERE id=$1",
                )
                .bind(id)
                .bind(title)
                .bind(description)
                .bind(input.owner.as_deref())
                .bind(input.impact.as_deref())
                .execute(&mut *tx)
                .await?;
                content.to_owned()
            }
            "notify" | "archive" => {
                let archiving = input.action == "archive";
                if ids.is_empty() && !archiving {
                    return Err(bad("Choisissez les tickets à informer."));
                }
                for &ticket_id in ids.iter() {
                    let mut ticket = tickets::locked(&mut tx, &actor, ticket_id).await?;
                    if !tickets::belongs_to(&ticket, id) {
                        return Err(conflict(
                            "Au moins un ticket sélectionné n’est plus actif ou rattaché à cet incident.",
                        ));
                    }
                    if archiving {
                        tickets::archive(&mut tx, &actor, &mut ticket, content).await?;
                        tickets::history(&mut tx, &actor, ticket_id, "archive", None, false)
                            .await?;
                    } else {
                        tickets::insert_message(&mut tx, &actor, ticket_id, content, false).await?;
                    }
                    tickets::save(&mut tx, &ticket).await?;
                }
                sqlx::query(
                    "UPDATE cp_support_incidents SET updated_at=now(),status=$2 WHERE id=$1",
                )
                .bind(id)
                .bind(if archiving { "archived" } else { "open" })
                .execute(&mut *tx)
                .await?;
                format!("{} ticket(s) sélectionné(s) · {content}", ids.len())
            }
            _ => return Err(bad("Action d’incident inconnue.")),
        };
        history(&mut tx, &actor, id, &input.action, &note).await?;
        operation.finish(&mut tx, id).await?;
    }
    tx.commit().await?;
    Ok(Json(read_detail(&app.db, id).await?))
}

async fn history(
    tx: &mut Transaction<'_, Postgres>,
    actor: &SupportActor,
    id: Uuid,
    action: &str,
    text: &str,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO cp_support_incident_history(incident_id,actor_id,author,action,text) VALUES($1,$2,$3,$4,$5)")
        .bind(id).bind(actor.id()).bind(actor.name()).bind(action).bind(text).execute(&mut **tx).await?;
    Ok(())
}
