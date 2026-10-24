use super::*;
use std::collections::BTreeMap;
pub struct Hl7V26 {
    mapping: Mapping,
}
#[derive(Debug)]
pub struct Hl7Event {
    pub source: String,
    pub facility: String,
    pub event_time: String,
    pub message_id: String,
    pub event: String,
    pub source_time: String,
    pub context: PatientContext,
}
struct Encoding {
    field: char,
    component: char,
    repeat: char,
    escape: char,
    sub: char,
}
impl Encoding {
    fn text(&self, s: &str) -> Result<String, InteropError> {
        if s == "\"\"" {
            return Ok(String::new());
        }
        let mut out = String::new();
        let mut chunks = s.split(self.escape);
        out.push_str(chunks.next().unwrap_or_default());
        while let Some(code) = chunks.next() {
            let Some(rest) = chunks.next() else {
                return Err(InteropError::Invalid);
            };
            out.push(match code {
                "F" => self.field,
                "S" => self.component,
                "R" => self.repeat,
                "E" => self.escape,
                "T" => self.sub,
                _ => return Err(InteropError::Unsupported),
            });
            out.push_str(rest);
        }
        Ok(out)
    }
}
impl Hl7V26 {
    pub fn new(mapping: Mapping) -> Self {
        Self { mapping }
    }
    pub fn decode(&self, input: &str) -> Result<Hl7Event, InteropError> {
        if input.len() > 1_048_576 {
            return Err(InteropError::Limit);
        }
        // ER7 text only; MLLP framing is deliberately not an active transport here.
        let first = input.split('\r').next().ok_or(InteropError::Invalid)?;
        if !first.starts_with("MSH") {
            return Err(InteropError::Unsupported);
        }
        let sep = first.chars().nth(3).ok_or(InteropError::Invalid)?;
        if !sep.is_ascii_punctuation() {
            return Err(InteropError::Unsupported);
        }
        let msh: Vec<_> = first.split(sep).collect();
        let enc = msh.get(1).ok_or(InteropError::Invalid)?;
        if enc.len() != 4 || !enc.is_ascii() {
            return Err(InteropError::Invalid);
        }
        let chars: Vec<_> = enc.chars().collect();
        let e = Encoding {
            field: sep,
            component: chars[0],
            repeat: chars[1],
            escape: chars[2],
            sub: chars[3],
        };
        let charset = msh.get(17).copied().unwrap_or("");
        if !matches!(charset, "" | "ASCII" | "UNICODE UTF-8")
            || (charset != "UNICODE UTF-8" && !input.is_ascii())
        {
            return Err(InteropError::Unsupported);
        }
        let mut delimiters = chars.clone();
        delimiters.push(sep);
        delimiters.sort();
        delimiters.dedup();
        if delimiters.len() != 5
            || delimiters
                .iter()
                .any(|c| c.is_alphanumeric() || c.is_control())
        {
            return Err(InteropError::Invalid);
        }
        if msh.get(11) != Some(&"2.6") {
            return Err(InteropError::Unsupported);
        }
        let message_type: Vec<_> = msh
            .get(8)
            .ok_or(InteropError::Invalid)?
            .split(e.component)
            .collect();
        if message_type.first() != Some(&"ADT") {
            return Err(InteropError::Unsupported);
        }
        let event = *message_type.get(1).ok_or(InteropError::Invalid)?;
        if !matches!(event, "A01" | "A02" | "A03" | "A08") {
            return Err(InteropError::Unsupported);
        }
        let structure = *message_type.get(2).ok_or(InteropError::Invalid)?;
        let expected = match event {
            "A02" => "ADT_A02",
            "A03" => "ADT_A03",
            _ => "ADT_A01",
        };
        if structure != expected {
            return Err(InteropError::Invalid);
        }
        let mut segments = BTreeMap::new();
        for line in input.split('\r').filter(|s| !s.is_empty()) {
            if line.contains('\n') || line.chars().any(|c| c.is_control()) {
                return Err(InteropError::Invalid);
            }
            let fields: Vec<_> = line.split(sep).collect();
            let tag = fields[0];
            if !matches!(tag, "MSH" | "EVN" | "PID" | "PV1") {
                return Err(InteropError::Unsupported);
            }
            if segments.insert(tag, fields).is_some() {
                return Err(InteropError::Ambiguous);
            }
        }
        let evn = segments.get("EVN").ok_or(InteropError::Invalid)?;
        if evn.get(1).is_some_and(|v| !v.is_empty() && *v != event) {
            return Err(InteropError::Invalid);
        }
        let event_time = evn.get(2).copied().unwrap_or("");
        if chrono::DateTime::parse_from_str(event_time, "%Y%m%d%H%M%S%z").is_err() {
            return Err(InteropError::Unsupported);
        }
        let pid = segments.get("PID").ok_or(InteropError::Invalid)?;
        let pv = segments.get("PV1").ok_or(InteropError::Invalid)?;
        let field = |v: &Vec<&str>, i| v.get(i).copied().unwrap_or("").to_owned();
        let ids = |s: &str| -> Result<Vec<Identifier>, InteropError> {
            let mut ids = Vec::new();
            for rep in s.split(e.repeat) {
                let c: Vec<_> = rep.split(e.component).collect();
                let value = e.text(c.first().copied().unwrap_or(""))?;
                let authority = c.get(3).ok_or(InteropError::Unresolved)?;
                let system = self
                    .mapping
                    .authorities
                    .get(*authority)
                    .ok_or(InteropError::Unresolved)?
                    .clone();
                if value.is_empty() || system.is_empty() {
                    return Err(InteropError::Invalid);
                }
                let id = Identifier { system, value };
                if ids.contains(&id) {
                    return Err(InteropError::Ambiguous);
                }
                ids.push(id);
            }
            Ok(ids)
        };
        let mut names = Vec::new();
        for rep in field(pid, 5).split(e.repeat) {
            let c: Vec<_> = rep.split(e.component).collect();
            if c.iter()
                .enumerate()
                .any(|(i, v)| !v.is_empty() && ((3..=5).contains(&i) || i >= 7))
            {
                return Err(InteropError::Unsupported);
            }
            if c.first().is_none_or(|s| s.is_empty()) || c.iter().any(|s| s.contains(e.sub)) {
                return Err(InteropError::Unsupported);
            }
            let family = e.text(c[0])?;
            if family.is_empty() {
                return Err(InteropError::Invalid);
            }
            let mut given = Vec::new();
            for v in c.iter().take(3).skip(1).filter(|v| !v.is_empty()) {
                given.push(e.text(v)?)
            }
            let usage = match c.get(6).copied().unwrap_or("") {
                "L" => Some("official".to_owned()),
                "" => None,
                _ => return Err(InteropError::Unsupported),
            };
            names.push(PersonName {
                family,
                given,
                usage,
            });
        }
        let birth = field(pid, 7);
        let birth_date = if birth.is_empty() || birth == "\"\"" {
            None
        } else {
            if !birth.bytes().all(|b| b.is_ascii_digit()) {
                return Err(InteropError::Unsupported);
            }
            let formatted = match birth.len() {
                4 => birth.clone(),
                6 => format!("{}-{}", &birth[..4], &birth[4..]),
                8 => format!("{}-{}-{}", &birth[..4], &birth[4..6], &birth[6..]),
                _ => return Err(InteropError::Unsupported),
            };
            Some(date(&formatted)?)
        };
        let gender = match field(pid, 8).as_str() {
            "M" => Some("male"),
            "F" => Some("female"),
            "O" => Some("other"),
            "U" => Some("unknown"),
            "" | "\"\"" => None,
            _ => return Err(InteropError::Unsupported),
        }
        .map(str::to_owned);
        let loc = field(pv, 3);
        let location = if loc.is_empty() || loc == "\"\"" {
            None
        } else {
            let c: Vec<_> = loc.split(e.component).collect();
            if c.len() > 4 || c.iter().any(|v| v.contains(e.sub) || v.contains(e.repeat)) {
                return Err(InteropError::Unsupported);
            }
            let at = |i| -> Result<Option<String>, InteropError> {
                let s = e.text(c.get(i).copied().unwrap_or(""))?;
                Ok((!s.is_empty()).then_some(s))
            };
            Some(LocationPath {
                facility: at(3)?,
                unit: at(0)?,
                room: at(1)?,
                bed: at(2)?,
            })
        };
        let message_id = e.text(msh.get(9).copied().unwrap_or(""))?;
        let source = e.text(msh.get(2).copied().unwrap_or(""))?;
        let facility = e.text(msh.get(3).copied().unwrap_or(""))?;
        if message_id.is_empty() || source.is_empty() || facility.is_empty() {
            return Err(InteropError::Invalid);
        }
        let source_time = msh.get(6).copied().unwrap_or("");
        if chrono::DateTime::parse_from_str(source_time, "%Y%m%d%H%M%S%z").is_err() {
            return Err(InteropError::Unsupported);
        }
        Ok(Hl7Event {
            source,
            facility,
            event_time: event_time.to_owned(),
            message_id,
            event: event.to_owned(),
            source_time: source_time.to_owned(),
            context: PatientContext {
                patient: Patient {
                    identifiers: ids(&field(pid, 3))?,
                    names,
                    birth_date,
                    gender,
                },
                encounter: Encounter {
                    identifiers: ids(&field(pv, 19))?,
                    status: match event {
                        "A01" | "A02" => Some("in-progress".to_owned()),
                        "A03" => Some("finished".to_owned()),
                        _ => None,
                    },
                },
                location,
            },
        })
    }
}
