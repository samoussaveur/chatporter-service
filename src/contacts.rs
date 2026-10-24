use serde_json::Value;

/// Merge a contact batch: the native client posts additions, not a full replacement.
pub fn merge(mut existing: Vec<Value>, incoming: Vec<Value>) -> Result<Vec<Value>, &'static str> {
    if incoming.is_empty() || incoming.len() > 1000 {
        return Err("Liste de contacts invalide.");
    }
    for mut contact in incoming {
        let object = contact.as_object_mut().ok_or("Contact invalide.")?;
        let mxid = object
            .get("mxid")
            .and_then(Value::as_str)
            .filter(|id| {
                id.starts_with('@')
                    && id[1..]
                        .split_once(':')
                        .is_some_and(|(name, server)| !name.is_empty() && !server.is_empty())
            })
            .ok_or("Identifiant Matrix du contact invalide.")?
            .to_string();
        object.insert("id".into(), Value::String(mxid.clone()));
        object.insert("active".into(), Value::Bool(true));
        if let Some(index) = existing
            .iter()
            .position(|value| value["mxid"].as_str() == Some(&mxid))
        {
            let saved = existing[index]
                .as_object_mut()
                .ok_or("Contact enregistré invalide.")?;
            for (key, value) in object.iter() {
                if !value.is_null() {
                    saved.insert(key.clone(), value.clone());
                }
            }
        } else {
            existing.push(contact);
        }
    }
    if existing.len() > 1000 {
        return Err("Le carnet contient trop de contacts.");
    }
    Ok(existing)
}
