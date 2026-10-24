//! Opt-in, read-only SIH adapters. No routes, database writes or transport transitions.
mod fhir;
mod hl7;
pub use fhir::FhirR4;
pub use hl7::{Hl7Event, Hl7V26};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteropError {
    Unsupported,
    Invalid,
    Ambiguous,
    Unresolved,
    Limit,
    Remote,
}
impl std::fmt::Display for InteropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Échange SIH refusé ({self:?}).")
    }
}
impl std::error::Error for InteropError {}
#[derive(Clone)]
pub struct Mapping {
    pub(crate) authorities: BTreeMap<String, String>,
    pub(crate) location_system: String,
}
impl Mapping {
    pub fn new<'a>(
        authorities: impl IntoIterator<Item = (&'a str, &'a str)>,
        location_system: &str,
    ) -> Self {
        Self {
            authorities: authorities
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
            location_system: location_system.to_owned(),
        }
    }
    pub(crate) fn known_system(&self, s: &str) -> bool {
        self.authorities.values().any(|v| v == s)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identifier {
    pub system: String,
    pub value: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersonName {
    pub family: String,
    pub given: Vec<String>,
    pub usage: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Patient {
    pub identifiers: Vec<Identifier>,
    pub names: Vec<PersonName>,
    pub birth_date: Option<String>,
    pub gender: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Encounter {
    pub identifiers: Vec<Identifier>,
    pub status: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct LocationPath {
    pub facility: Option<String>,
    pub unit: Option<String>,
    pub room: Option<String>,
    pub bed: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatientContext {
    pub patient: Patient,
    pub encounter: Encounter,
    pub location: Option<LocationPath>,
}
pub(crate) fn date(s: &str) -> Result<String, InteropError> {
    use chrono::NaiveDate;
    let valid = match s.len() {
        4 => {
            s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<i32>().is_ok_and(|v| (1..=9999).contains(&v))
        }
        7 => NaiveDate::parse_from_str(&format!("{s}-01"), "%Y-%m-%d").is_ok(),
        10 => NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok(),
        _ => false,
    };
    if !valid
        || !s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Err(InteropError::Invalid);
    }
    Ok(s.to_owned())
}
mod client;
pub use client::FhirClient;
