use super::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
pub struct FhirR4 {
    mapping: Mapping,
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, InteropError> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(InteropError::Invalid)
}
impl FhirR4 {
    pub fn new(mapping: Mapping) -> Self {
        Self { mapping }
    }
    fn identifiers(&self, r: &Value, location: bool) -> Result<Vec<Identifier>, InteropError> {
        let a = r
            .get("identifier")
            .and_then(Value::as_array)
            .ok_or(InteropError::Unresolved)?;
        let mut ids = Vec::new();
        for id in a {
            let system = text(id, "system")?;
            let value = text(id, "value")?;
            if (location && system != self.mapping.location_system)
                || (!location && !self.mapping.known_system(system))
            {
                return Err(InteropError::Unresolved);
            }
            let id = Identifier {
                system: system.to_owned(),
                value: value.to_owned(),
            };
            if ids.contains(&id) {
                return Err(InteropError::Ambiguous);
            }
            ids.push(id);
        }
        if ids.is_empty() {
            return Err(InteropError::Unresolved);
        }
        Ok(ids)
    }
    pub fn decode(&self, bundle: &Value) -> Result<PatientContext, InteropError> {
        if bundle.get("resourceType").and_then(Value::as_str) != Some("Bundle") {
            return Err(InteropError::Unsupported);
        }
        if !matches!(
            bundle.get("type").and_then(Value::as_str),
            Some("collection" | "searchset")
        ) {
            return Err(InteropError::Unsupported);
        }
        let entries = bundle
            .get("entry")
            .and_then(Value::as_array)
            .ok_or(InteropError::Invalid)?;
        if entries.len() > 2000 {
            return Err(InteropError::Limit);
        }
        let mut resources = BTreeMap::new();
        let mut encounters = Vec::new();
        for entry in entries {
            let r = entry.get("resource").ok_or(InteropError::Invalid)?;
            let kind = text(r, "resourceType")?;
            if kind == "OperationOutcome" {
                return Err(InteropError::Remote);
            }
            if !matches!(kind, "Patient" | "Encounter" | "Location") {
                return Err(InteropError::Unsupported);
            }
            let id = text(r, "id")?;
            if id.len() > 64
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
            {
                return Err(InteropError::Invalid);
            }
            let key = format!("{kind}/{id}");
            if resources.insert(key, r).is_some() {
                return Err(InteropError::Ambiguous);
            }
            if let Some(url) = entry.get("fullUrl") {
                let url = url.as_str().ok_or(InteropError::Invalid)?;
                if resources.insert(url.to_owned(), r).is_some() {
                    return Err(InteropError::Ambiguous);
                }
            }
            if kind == "Encounter" {
                encounters.push(r)
            }
        }
        if encounters.len() != 1 {
            return Err(InteropError::Ambiguous);
        }
        let enc = encounters[0];
        let subject = text(&enc["subject"], "reference")?;
        let patient = *resources.get(subject).ok_or(InteropError::Unresolved)?;
        if text(patient, "resourceType")? != "Patient" {
            return Err(InteropError::Invalid);
        }
        if patient
            .get("active")
            .is_some_and(|active| active.as_bool() != Some(true))
        {
            return Err(InteropError::Unresolved);
        }
        let mut names = Vec::new();
        for n in patient
            .get("name")
            .and_then(Value::as_array)
            .ok_or(InteropError::Invalid)?
        {
            if ["prefix", "suffix"].iter().any(|key| {
                n.get(*key)
                    .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
            }) {
                return Err(InteropError::Unsupported);
            }
            let family = text(n, "family")?.to_owned();
            let mut given = Vec::new();
            if let Some(a) = n.get("given") {
                for value in a.as_array().ok_or(InteropError::Invalid)? {
                    given.push(
                        value
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or(InteropError::Invalid)?
                            .to_owned(),
                    )
                }
            }
            let usage = match n.get("use") {
                None => None,
                Some(v) => {
                    let s = v.as_str().ok_or(InteropError::Invalid)?;
                    if !matches!(
                        s,
                        "usual" | "official" | "temp" | "nickname" | "anonymous" | "old" | "maiden"
                    ) {
                        return Err(InteropError::Invalid);
                    }
                    Some(s.to_owned())
                }
            };
            names.push(PersonName {
                family,
                given,
                usage,
            });
        }
        if names.is_empty() {
            return Err(InteropError::Unresolved);
        }
        let birth_date = patient
            .get("birthDate")
            .map(|v| v.as_str().ok_or(InteropError::Invalid).and_then(date))
            .transpose()?;
        let gender = patient
            .get("gender")
            .map(|v| {
                let s = v.as_str().ok_or(InteropError::Invalid)?;
                if !matches!(s, "male" | "female" | "other" | "unknown") {
                    return Err(InteropError::Invalid);
                }
                Ok(s.to_owned())
            })
            .transpose()?;
        let status = text(enc, "status")?;
        if !matches!(
            status,
            "planned"
                | "arrived"
                | "triaged"
                | "in-progress"
                | "onleave"
                | "finished"
                | "cancelled"
                | "entered-in-error"
                | "unknown"
        ) {
            return Err(InteropError::Invalid);
        }
        let mut active = Vec::new();
        if let Some(locs) = enc.get("location") {
            for l in locs.as_array().ok_or(InteropError::Invalid)? {
                match l.get("status").and_then(Value::as_str) {
                    Some("active") => active.push(text(&l["location"], "reference")?.to_owned()),
                    Some("planned" | "reserved" | "completed") => {}
                    _ => return Err(InteropError::Unresolved),
                }
            }
        }
        if active.len() > 1 {
            return Err(InteropError::Ambiguous);
        }
        let location = if let Some(mut key) = active.pop() {
            let mut path = LocationPath::default();
            let mut visited = BTreeSet::new();
            loop {
                if visited.len() >= 16 {
                    return Err(InteropError::Limit);
                }
                let l = *resources.get(&key).ok_or(InteropError::Unresolved)?;
                if text(l, "resourceType")? != "Location" {
                    return Err(InteropError::Invalid);
                }
                if !visited.insert(text(l, "id")?.to_owned()) {
                    return Err(InteropError::Ambiguous);
                }
                if l.get("status")
                    .is_some_and(|s| s.as_str() != Some("active"))
                {
                    return Err(InteropError::Unresolved);
                }
                let codes = l["physicalType"]["coding"]
                    .as_array()
                    .ok_or(InteropError::Unresolved)?;
                let codes: Vec<_> = codes
                    .iter()
                    .filter(|c| {
                        c["system"].as_str()
                            == Some("http://terminology.hl7.org/CodeSystem/location-physical-type")
                    })
                    .collect();
                if codes.len() != 1 {
                    return Err(InteropError::Ambiguous);
                }
                let ids = self.identifiers(l, true)?;
                if ids.len() != 1 {
                    return Err(InteropError::Ambiguous);
                }
                let target = match text(codes[0], "code")? {
                    "si" => &mut path.facility,
                    "wa" => &mut path.unit,
                    "ro" => &mut path.room,
                    "bd" => &mut path.bed,
                    _ => return Err(InteropError::Unsupported),
                };
                if target.replace(ids[0].value.clone()).is_some() {
                    return Err(InteropError::Ambiguous);
                }
                if let Some(parent) = l.get("partOf") {
                    key = text(parent, "reference")?.to_owned()
                } else {
                    break;
                }
            }
            Some(path)
        } else {
            None
        };
        Ok(PatientContext {
            patient: Patient {
                identifiers: self.identifiers(patient, false)?,
                names,
                birth_date,
                gender,
            },
            encounter: Encounter {
                identifiers: self.identifiers(enc, false)?,
                status: Some(status.to_owned()),
            },
            location,
        })
    }
}
