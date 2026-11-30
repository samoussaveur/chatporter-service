use super::*;

#[derive(Deserialize)]
pub(super) struct ArchiveQuery {
    group: Option<String>,
    period: Option<chrono::NaiveDate>,
    q: Option<String>,
    offset: Option<i64>,
}

pub(super) async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<ArchiveQuery>,
) -> Result<Json<Value>, Error> {
    identity(&app, &headers).await?;
    let group = query.group.as_deref().unwrap_or("day");
    if !matches!(group, "day" | "week" | "month" | "year" | "flat") {
        return Err(bad("Regroupement inconnu."));
    }
    let q = query.q.as_deref().unwrap_or("").trim();
    if q.chars().count() > 250 {
        return Err(bad("Recherche trop longue."));
    }
    let offset = query.offset.unwrap_or(0).clamp(0, 1_000_000);
    // Historical closed rows without retained events use their last update.
    // Archived rows cannot receive messages or other edits until reopened.
    let archived = format!(
        "WITH archived AS (
            SELECT r.*, COALESCE(e.created_at,r.updated_at) AS archived_at
            FROM ({}) r
            LEFT JOIN LATERAL (
                SELECT created_at FROM cp_events
                WHERE request_id=r.id AND kind='transition' AND content->'after'->>'status'='archived'
                ORDER BY id DESC LIMIT 1
            ) e ON true
            WHERE r.assignment->>'status'='archived'
              AND (strpos(lower(concat_ws(' ',r.data->>'last_name',r.data->>'first_name',
                  r.data->>'origin',r.data->>'destination',r.reference,r.id::text)), lower($1))>0
                  OR EXISTS (SELECT 1 FROM jsonb_array_elements(r.data->'additional_destinations') AS place
                             WHERE strpos(lower(place->>'name'),lower($1))>0))
        ), periods AS (
            SELECT archived.*, date_trunc($2,archived_at AT TIME ZONE 'Europe/Paris')::date AS period
            FROM archived
        )",
        select_requests()
    );
    let bucket = if group == "flat" { "day" } else { group };
    if group != "flat" && query.period.is_none() {
        let rows = sqlx::query(&format!(
            "{archived} SELECT period,count(*) AS total FROM periods GROUP BY period ORDER BY period DESC LIMIT 31 OFFSET $3"
        ))
        .bind(q).bind(bucket).bind(offset).fetch_all(&app.db).await?;
        let groups: Vec<_> = rows
            .iter()
            .take(30)
            .map(|r| {
                json!({
                    "period":r.get::<chrono::NaiveDate,_>("period"),
                    "count":r.get::<i64,_>("total")
                })
            })
            .collect();
        return Ok(Json(json!({"groups":groups,"more":rows.len()>30})));
    }
    let rows = sqlx::query(&format!(
        "{archived} SELECT * FROM periods WHERE ($3::date IS NULL OR period=$3)
         ORDER BY archived_at DESC,id LIMIT 31 OFFSET $4"
    ))
    .bind(q)
    .bind(bucket)
    .bind(query.period)
    .bind(offset)
    .fetch_all(&app.db)
    .await?;
    let items: Vec<_> = rows
        .iter()
        .take(30)
        .map(|r| {
            let mut value = row_json(r);
            value["archived_at"] = json!(r.get::<chrono::DateTime<chrono::Utc>, _>("archived_at"));
            value
        })
        .collect();
    Ok(Json(json!({"items":items,"more":rows.len()>30})))
}
