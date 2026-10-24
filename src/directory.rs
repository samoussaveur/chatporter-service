//! Institution directory, sourced from Matrix rather than a second account registry.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DirectoryUser {
    pub user_id: String,
    pub display_name: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct DirectoryResults {
    pub results: Vec<DirectoryUser>,
    pub limited: bool,
}
pub fn restrict(
    users: Vec<DirectoryUser>,
    server: &str,
    requester: &str,
    limit: usize,
    upstream_limited: bool,
) -> DirectoryResults {
    let mut seen = HashSet::new();
    let mut eligible: Vec<_> = users
        .into_iter()
        .filter(|user| {
            let local = user
                .user_id
                .strip_prefix('@')
                .and_then(|id| id.split_once(':'));
            local.is_some_and(|(name, domain)| !name.is_empty() && domain == server)
                && user.user_id != requester
                && seen.insert(user.user_id.clone())
        })
        .collect();
    let limited = upstream_limited || eligible.len() > limit;
    eligible.truncate(limit);
    DirectoryResults {
        results: eligible,
        limited,
    }
}
