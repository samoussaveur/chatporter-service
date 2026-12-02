use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_requires_a_sufficient_volume_and_diversity() {
        assert!(!publishable(9, 3));
        assert!(!publishable(10, 2));
        assert!(publishable(10, 3));
    }
}

const MIN_REQUESTS: i64 = 10;
const MIN_AGENTS: i64 = 3;

fn publishable(volume: i64, contributors: i64) -> bool {
    volume >= MIN_REQUESTS && contributors >= MIN_AGENTS
}

#[derive(Clone, Deserialize)]
pub(super) struct Filters {
    from: chrono::NaiveDate,
    to: chrono::NaiveDate,
    scale: String,
    origin: Option<String>,
    destination: Option<String>,
    kind: Option<String>,
    #[serde(default)]
    compare: bool,
}

impl Filters {
    fn previous(&self) -> Result<Self, Error> {
        let span = self.to - self.from + chrono::Duration::days(1);
        Ok(Self {
            from: self
                .from
                .checked_sub_signed(span)
                .ok_or_else(|| bad("Période précédente invalide."))?,
            to: self
                .from
                .pred_opt()
                .ok_or_else(|| bad("Période précédente invalide."))?,
            ..self.clone()
        })
    }
}

async fn authorized(app: &App, headers: &HeaderMap) -> Result<(), Error> {
    let actor = identity(app, headers).await?;
    if !actor.regulator()
        || app.directory_server.as_deref().filter(|s| !s.is_empty())
            != actor.id.split_once(':').map(|(_, server)| server)
    {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Activité réservée aux Admins et Régulateurs de l’établissement.".into(),
        ));
    }
    Ok(())
}

fn places() -> Vec<Value> {
    let catalog: Vec<Value> = serde_json::from_str(include_str!("transport_locations.json"))
        .expect("valid location reference");
    catalog
        .into_iter()
        .filter(|p| p["parent_id"].is_null())
        .map(|p| json!({"id":p["id"],"label":p["full_name"]}))
        .collect()
}

pub(super) async fn options(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    authorized(&app, &headers).await?;
    Ok(Json(json!({"places":places()})))
}

pub(super) async fn report(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filters): Query<Filters>,
) -> Result<Json<Value>, Error> {
    authorized(&app, &headers).await?;
    Ok(Json(report_data(&app, &filters).await?))
}

async fn report_data(app: &App, f: &Filters) -> Result<Value, Error> {
    let days = (f.to - f.from).num_days();
    if !(0..=731).contains(&days)
        || !matches!(f.scale.as_str(), "hour" | "day" | "week" | "month" | "year")
        || f.scale == "hour" && days > 6
        || f.scale == "day" && days > 92
    {
        return Err(bad(
            "Période ou échelle invalide. Limite : 7 jours en heures, 93 jours en jours, 2 ans pour les autres vues.",
        ));
    }
    if f.kind.as_deref().is_some_and(|v| {
        !matches!(
            v,
            "patient_transfer" | "specimen" | "equipment" | "transfer_assistance" | "legacy"
        )
    }) {
        return Err(bad("Type de demande inconnu."));
    }
    let locations = places();
    for filter in [&f.origin, &f.destination].into_iter().flatten() {
        if !locations
            .iter()
            .any(|place| place["id"].as_str() == Some(filter))
        {
            return Err(bad("Service introuvable dans le référentiel."));
        }
    }
    let mut tx = app.db.begin().await?;
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    sqlx::query("SET LOCAL statement_timeout = '15s'")
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(include_str!("activity.sql"))
        .persistent(false)
        .bind(f.from)
        .bind(f.to)
        .bind(&f.scale)
        .bind(&f.origin)
        .bind(&f.destination)
        .bind(&f.kind)
        .bind(MIN_REQUESTS)
        .bind(MIN_AGENTS)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut series = Vec::new();
    let mut types = Vec::new();
    let mut summary = Value::Null;
    let mut flows = json!([]);
    for r in rows {
        let bucket: Option<String> = r.get("bucket");
        let kind: Option<String> = r.get("kind");
        let count: i64 = r.get("received");
        let volume_ok: bool = r.get("volume_ok");
        let perf_ok =
            r.get::<bool, _>("perf_ok") && publishable(r.get("completed"), r.get("staff"));
        let result = json!({
            "period":bucket,"kind":kind,
            "received":volume_ok.then_some(count),
            "open":volume_ok.then(||r.get::<i64,_>("open")),
            "completed":perf_ok.then(||r.get::<i64,_>("completed")),
            "average_minutes":if perf_ok {r.get::<Option<f64>,_>("average_minutes")} else {None},
            "median_minutes":if perf_ok {r.get::<Option<f64>,_>("median_minutes")} else {None},
            "p90_minutes":if perf_ok {r.get::<Option<f64>,_>("p90_minutes")} else {None},
            "assignment_minutes":if perf_ok {r.get::<Option<f64>,_>("assignment_minutes")} else {None},
            "total_minutes":if perf_ok {r.get::<Option<f64>,_>("total_minutes")} else {None},
            "instruction_minutes":if perf_ok {r.get::<Option<f64>,_>("instruction_minutes")} else {None}
        });
        if bucket.is_some() {
            series.push(result);
        } else if kind.is_some() {
            types.push(result);
        } else {
            summary = result;
            flows = r
                .get::<Option<Value>, _>("flows")
                .unwrap_or_else(|| json!([]));
        }
    }
    Ok(
        json!({"summary":summary,"series":series,"types":types,"flows":flows,"generated_at":chrono::Utc::now()}),
    )
}

pub(super) async fn csv(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filters): Query<Filters>,
) -> Result<impl IntoResponse, Error> {
    authorized(&app, &headers).await?;
    let data = report_data(&app, &filters).await?;
    let previous = if filters.compare {
        let previous = filters.previous()?;
        let report = report_data(&app, &previous).await?;
        Some((previous, report))
    } else {
        None
    };
    let places = places();
    let label = |id: Option<&str>| {
        id.and_then(|id| places.iter().find(|p| p["id"].as_str() == Some(id)))
            .and_then(|p| p["label"].as_str())
            .unwrap_or_else(|| {
                if id.is_some() {
                    "Service non renseigné"
                } else {
                    "Tous"
                }
            })
    };
    let mut csv = String::from(
        "\u{feff}Vue;Periode;Type;Origine;Destination;Du;Au;Recues;Ouvertes;Accomplies;Moyenne min;Mediane min;P90 min;Affectation min;Total min;Instruction min;Comparaison\r\n",
    );
    let quote = |s: &str| {
        let guard = s.trim_start().starts_with(['=', '+', '-', '@', '\t', '\r']);
        format!(
            "\"{}{}\"",
            if guard { "'" } else { "" },
            s.replace('"', "\"\"")
        )
    };
    let mut write = |category: &str, row: &Value, filters: &Filters, period: &str| {
        let mut cells = vec![
            category.to_string(),
            row["period"].as_str().unwrap_or("").to_string(),
            row["kind"]
                .as_str()
                .unwrap_or(filters.kind.as_deref().unwrap_or("Tous"))
                .to_string(),
            label(row["departure"].as_str().or(filters.origin.as_deref())).to_string(),
            label(row["arrival"].as_str().or(filters.destination.as_deref())).to_string(),
            filters.from.to_string(),
            filters.to.to_string(),
        ];
        for key in [
            "received",
            "open",
            "completed",
            "average_minutes",
            "median_minutes",
            "p90_minutes",
            "assignment_minutes",
            "total_minutes",
            "instruction_minutes",
        ] {
            cells.push(
                row[key]
                    .as_number()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "Non publiable".into()),
            );
        }
        cells.push(period.to_string());
        csv.push_str(&cells.iter().map(|s| quote(s)).collect::<Vec<_>>().join(";"));
        csv.push_str("\r\n");
    };
    for (filter, data, period) in std::iter::once((&filters, &data, "Période sélectionnée"))
        .chain(previous.as_ref().map(|(f, d)| (f, d, "Période précédente")))
    {
        if !data["summary"].is_null() {
            write("Synthèse", &data["summary"], filter, period);
        }
        for (key, category) in [("series", "Période"), ("types", "Type")] {
            if let Some(rows) = data[key].as_array() {
                for row in rows {
                    write(category, row, filter, period);
                }
            }
        }
        if let Some(rows) = data["flows"].as_array() {
            for row in rows {
                let category = match row["axis"].as_str() {
                    Some("origins") => "Départs",
                    Some("destinations") => "Destinations",
                    Some("routes") => "Trajets",
                    _ => continue,
                };
                write(category, row, filter, period);
            }
        }
    }
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=activite-brancardage.csv",
            ),
        ],
        csv,
    ))
}
