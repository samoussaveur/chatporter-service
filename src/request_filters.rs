use super::*;

#[derive(Default, Deserialize)]
pub(super) struct RequestFilters {
    origin: Option<String>,
    destination: Option<String>,
    kinds: Option<String>,
    timing: Option<String>,
    pub(super) from: Option<chrono::NaiveDate>,
    pub(super) to: Option<chrono::NaiveDate>,
    pub(super) sort: Option<String>,
}

pub(super) struct ValidatedFilters {
    pub(super) origin: Option<String>,
    pub(super) destination: Option<String>,
    pub(super) kinds: Vec<String>,
    pub(super) timing: Option<String>,
    pub(super) from: Option<chrono::NaiveDate>,
    pub(super) to: Option<chrono::NaiveDate>,
    pub(super) by_appointment: bool,
}

impl RequestFilters {
    pub(super) fn validate(self) -> Result<ValidatedFilters, Error> {
        if self.from.zip(self.to).is_some_and(|(from, to)| from > to) {
            return Err(bad("La date de début doit précéder la date de fin."));
        }
        if !matches!(
            self.timing.as_deref(),
            None | Some("immediate" | "scheduled")
        ) {
            return Err(bad("Délai inconnu."));
        }
        let by_appointment = match (self.sort.as_deref(), self.timing.as_deref()) {
            (None, _) => false,
            (Some("appointment"), Some("scheduled")) => true,
            _ => return Err(bad("Le tri par rendez-vous exige le filtre Programmé.")),
        };
        let kinds: Vec<String> = self
            .kinds
            .as_deref()
            .map(|kinds| kinds.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        if kinds.iter().any(|kind| {
            !matches!(
                kind.as_str(),
                "patient_transfer" | "specimen" | "equipment" | "transfer_assistance"
            )
        }) {
            return Err(bad("Type de demande inconnu."));
        }
        if self.origin.is_some() || self.destination.is_some() {
            let catalog: Vec<Value> =
                serde_json::from_str(include_str!("transport_locations.json"))
                    .expect("valid location reference");
            for id in [&self.origin, &self.destination].into_iter().flatten() {
                if !catalog
                    .iter()
                    .any(|place| place["parent_id"].is_null() && place["id"].as_str() == Some(id))
                {
                    return Err(bad("Service introuvable dans le référentiel."));
                }
            }
        }
        Ok(ValidatedFilters {
            origin: self.origin,
            destination: self.destination,
            kinds,
            timing: self.timing,
            from: self.from,
            to: self.to,
            by_appointment,
        })
    }
}

// The caller supplies a fixed SQL timestamp expression and the first parameter index.
pub(super) fn predicate(first: usize, timestamp: &str) -> String {
    let (origin, destination, kinds, timing, from, to) =
        (first, first + 1, first + 2, first + 3, first + 4, first + 5);
    format!(
        "AND (${origin}::text IS NULL OR coalesce(r.data->'origin_location'->>'parent_id',
                  r.data->'origin_location'->>'id')=${origin})
         AND (${destination}::text IS NULL OR coalesce(r.data->'destination_location'->>'parent_id',
                  r.data->'destination_location'->>'id')=${destination}
              OR EXISTS (SELECT 1 FROM jsonb_array_elements(r.data->'additional_destinations') AS place
                  WHERE coalesce(place->'location'->>'parent_id',place->'location'->>'id')=${destination}))
         AND (cardinality(${kinds}::text[])=0 OR r.data->>'request_type'=ANY(${kinds}))
         AND (${timing}::text IS NULL OR r.data->>'timing'=${timing})
         AND (${from}::date IS NULL OR {timestamp} >= (${from}::date::timestamp AT TIME ZONE 'Europe/Paris'))
         AND (${to}::date IS NULL OR {timestamp} < ((${to}::date + 1)::timestamp AT TIME ZONE 'Europe/Paris'))"
    )
}
