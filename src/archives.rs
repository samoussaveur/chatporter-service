use super::*;

#[derive(Deserialize)]
pub(super) struct ArchiveQuery {
    group: Option<String>,
    period: Option<chrono::NaiveDate>,
    q: Option<String>,
    offset: Option<i64>,
    mine: Option<bool>,
    #[serde(flatten)]
    filters: request_filters::RequestFilters,
}

pub(super) async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<ArchiveQuery>,
) -> Result<Json<Value>, Error> {
    let actor = identity(&app, &headers).await?;
    let personal = query.mine.unwrap_or(false);
    let creator = personal.then_some(actor.id);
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
    let filters = query.filters.validate()?;
    let predicate = request_filters::predicate(5, "r.archived_at");
    let archived = format!(
        "WITH archived AS (
            SELECT r.*
            FROM ({}) r
            WHERE r.assignment->>'status'='archived'
              AND ($3::text IS NULL OR r.creator=$3)
              AND ($1='' OR strpos(lower(concat_ws(' ',r.data->>'last_name',r.data->>'first_name',
                  r.data->>'origin',r.data->>'destination',r.reference,r.id::text)), lower($1))>0
                  OR EXISTS (SELECT 1 FROM jsonb_array_elements(r.data->'additional_destinations') AS place
                             WHERE strpos(lower(place->>'name'),lower($1))>0))
              {predicate}
        ), periods AS (
            SELECT archived.*, date_trunc($2,archived_at AT TIME ZONE 'Europe/Paris')::date AS period
            FROM archived
        )",
        select_requests()
    );
    let bucket = if group == "flat" { "day" } else { group };
    if group != "flat" && query.period.is_none() {
        let rows = sqlx::query(&format!(
            "{archived} SELECT period,count(*) AS total,sum(count(*)) OVER ()::bigint AS match_count FROM periods GROUP BY period ORDER BY period DESC LIMIT 31 OFFSET $4"
        ))
        .bind(q).bind(bucket).bind(&creator).bind(offset)
        .bind(&filters.origin).bind(&filters.destination).bind(&filters.kinds)
        .bind(&filters.timing).bind(filters.from).bind(filters.to)
        .fetch_all(&app.db).await?;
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
        return Ok(Json(
            json!({"groups":groups,"more":rows.len()>30,"total":rows.first().map_or(0, |row| row.get::<i64, _>("match_count"))}),
        ));
    }
    let rows = sqlx::query(&format!(
        "{archived} SELECT *,count(*) OVER () AS match_count FROM periods WHERE ($11::date IS NULL OR (
            date_trunc($2, $11::date::timestamp)::date = $11
            AND archived_at >= ($11::date::timestamp AT TIME ZONE 'Europe/Paris')
            AND archived_at < (($11::date::timestamp + CASE $2
                WHEN 'week' THEN interval '1 week'
                WHEN 'month' THEN interval '1 month'
                WHEN 'year' THEN interval '1 year'
                ELSE interval '1 day' END) AT TIME ZONE 'Europe/Paris')))
         ORDER BY archived_at DESC,id LIMIT 31 OFFSET $4"
    ))
    .bind(q)
    .bind(bucket)
    .bind(&creator)
    .bind(offset)
    .bind(&filters.origin)
    .bind(&filters.destination)
    .bind(&filters.kinds)
    .bind(&filters.timing)
    .bind(filters.from)
    .bind(filters.to)
    .bind(query.period)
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
    Ok(Json(
        json!({"items":items,"more":rows.len()>30,"total":rows.first().map_or(0, |row| row.get::<i64, _>("match_count"))}),
    ))
}
