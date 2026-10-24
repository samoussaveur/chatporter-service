use super::InteropError;
use reqwest::{Client, Url};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};
/// Explicitly constructed, read-only FHIR R4 JSON client. Never auto-started.
pub struct FhirClient {
    base: Url,
    http: Client,
    bearer: Option<String>,
}
impl FhirClient {
    pub fn new(base: &str, bearer: Option<String>) -> Result<Self, InteropError> {
        Self::build(base, bearer, true)
    }
    fn build(base: &str, bearer: Option<String>, https: bool) -> Result<Self, InteropError> {
        let mut base = Url::parse(base).map_err(|_| InteropError::Invalid)?;
        if (https && base.scheme() != "https")
            || (!https && !matches!(base.scheme(), "http" | "https"))
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(InteropError::Invalid);
        }
        base.set_path(&format!("{}/", base.path().trim_end_matches('/')));
        let http = Client::builder()
            .https_only(https)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| InteropError::Remote)?;
        Ok(Self { base, http, bearer })
    }
    #[cfg(test)]
    fn test_client(base: &str) -> Result<Self, InteropError> {
        Self::build(base, None, false)
    }
    fn permitted(&self, url: &Url) -> Result<(), InteropError> {
        // Conservatively reject encoded path separators/dot segments rather than
        // allow a reverse proxy to decode them outside the configured FHIR base.
        if url.origin() != self.base.origin()
            || !url.path().starts_with(self.base.path())
            || url.path().contains('%')
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(InteropError::Unresolved);
        }
        Ok(())
    }
    async fn get(&self, url: Url) -> Result<Value, InteropError> {
        self.permitted(&url)?;
        let mut request = self.http.get(url).header("Accept", "application/fhir+json");
        if let Some(token) = &self.bearer {
            request = request.bearer_auth(token)
        }
        let mut response = request.send().await.map_err(|_| InteropError::Remote)?;
        if !response.status().is_success() {
            return Err(InteropError::Remote);
        }
        if response.content_length().is_some_and(|n| n > 1_048_576) {
            return Err(InteropError::Limit);
        }
        let media = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if media != "application/fhir+json" {
            return Err(InteropError::Unsupported);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| InteropError::Remote)? {
            if bytes.len() + chunk.len() > 1_048_576 {
                return Err(InteropError::Limit);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| InteropError::Invalid)
    }
    async fn capabilities(&self) -> Result<(), InteropError> {
        let v = self
            .get(
                self.base
                    .join("metadata")
                    .map_err(|_| InteropError::Invalid)?,
            )
            .await?;
        if v["resourceType"].as_str() != Some("CapabilityStatement")
            || v["fhirVersion"].as_str() != Some("4.0.1")
        {
            return Err(InteropError::Unsupported);
        }
        if !v["format"].as_array().is_some_and(|a| {
            a.iter()
                .any(|s| matches!(s.as_str(), Some("json" | "application/fhir+json")))
        }) {
            return Err(InteropError::Unsupported);
        }
        let rest = v["rest"].as_array().ok_or(InteropError::Unsupported)?;
        for (kind, interaction) in [
            ("Patient", "read"),
            ("Encounter", "search-type"),
            ("Location", "read"),
        ] {
            let supported = rest
                .iter()
                .filter(|r| r["mode"].as_str() == Some("server"))
                .filter_map(|r| r["resource"].as_array())
                .flatten()
                .any(|r| {
                    r["type"].as_str() == Some(kind)
                        && r["interaction"].as_array().is_some_and(|a| {
                            a.iter().any(|i| i["code"].as_str() == Some(interaction))
                        })
                });
            if !supported {
                return Err(InteropError::Unsupported);
            }
        }
        Ok(())
    }
    /// Fetch a bounded Bundle without following untrusted references or redirects.
    /// This does not retrieve references automatically or write patient data.
    pub async fn read_bundle(&self, relative: &str) -> Result<Value, InteropError> {
        let mut url = self
            .base
            .join(relative)
            .map_err(|_| InteropError::Invalid)?;
        self.permitted(&url)?;
        self.capabilities().await?;
        let mut visited = BTreeSet::new();
        let mut entries = Vec::new();
        for _ in 0..4 {
            if !visited.insert(url.to_string()) {
                return Err(InteropError::Ambiguous);
            }
            let v = self.get(url.clone()).await?;
            if v["resourceType"].as_str() != Some("Bundle")
                || !matches!(v["type"].as_str(), Some("searchset" | "collection"))
            {
                return Err(InteropError::Unsupported);
            }
            if let Some(page) = v.get("entry") {
                let page = page.as_array().ok_or(InteropError::Invalid)?;
                if entries.len() + page.len() > 2000 {
                    return Err(InteropError::Limit);
                }
                entries.extend(page.iter().cloned());
            }
            let mut next = None;
            if let Some(links) = v.get("link") {
                for link in links.as_array().ok_or(InteropError::Invalid)? {
                    if link["relation"].as_str() == Some("next") {
                        if next.is_some() {
                            return Err(InteropError::Ambiguous);
                        }
                        let target = link["url"].as_str().ok_or(InteropError::Invalid)?;
                        let target = url.join(target).map_err(|_| InteropError::Invalid)?;
                        self.permitted(&target)?;
                        next = Some(target);
                    }
                }
            }
            if let Some(n) = next {
                url = n
            } else {
                return Ok(
                    serde_json::json!({"resourceType":"Bundle","type":"collection","entry":entries}),
                );
            }
        }
        Err(InteropError::Limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    fn capability(version: &str) -> Value {
        json!({"resourceType":"CapabilityStatement","status":"active","kind":"instance","fhirVersion":version,"format":["application/fhir+json"],"rest":[{"mode":"server","resource":[{"type":"Patient","interaction":[{"code":"read"}]},{"type":"Encounter","interaction":[{"code":"search-type"}]},{"type":"Location","interaction":[{"code":"read"}]}]}]})
    }
    async fn server(responses: Vec<(u16, String)>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/fhir/", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            for (status, body) in responses {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut input = Vec::new();
                loop {
                    let mut buf = [0; 1024];
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    input.extend_from_slice(&buf[..n]);
                    if input.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    assert!(input.len() < 16384);
                }
                let redirect = if status == 302 {
                    "Location: /fhir/redirect\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {status} Test\r\n{redirect}Content-Type: application/fhir+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(response.as_bytes()).await;
            }
        });
        (url, handle)
    }
    fn page(next: Option<&str>) -> Value {
        let mut v = json!({"resourceType":"Bundle","type":"searchset","entry":[]});
        if let Some(n) = next {
            v["link"] = json!([{"relation":"next","url":n}]);
        }
        v
    }
    #[test]
    fn production_requires_https_and_disallows_url_credentials_queries_and_fragments() {
        for url in [
            "http://127.0.0.1:8080/fhir/",
            "https://user:password@example.invalid/fhir/",
            "https://example.invalid/fhir/?token=x",
            "https://example.invalid/fhir/#x",
        ] {
            assert!(FhirClient::new(url, None).is_err());
        }
        assert!(FhirClient::new("https://example.invalid/fhir/", None).is_ok());
    }
    #[tokio::test]
    async fn simulated_server_metadata_and_two_pages() {
        let (url, h) = server(vec![
            (200, capability("4.0.1").to_string()),
            (200, page(Some("Encounter?page=2")).to_string()),
            (200, page(None).to_string()),
        ])
        .await;
        let c = FhirClient::test_client(&url).unwrap();
        assert_eq!(
            c.read_bundle("Encounter?status=in-progress").await.unwrap()["entry"],
            json!([])
        );
        h.abort();
    }
    #[tokio::test]
    async fn wrong_version_xml_only_and_missing_resource_capabilities_are_rejected() {
        let mut xml = capability("4.0.1");
        xml["format"] = json!(["xml"]);
        let mut missing = capability("4.0.1");
        missing["rest"][0]["resource"] = json!([]);
        for cap in [capability("4.3.0"), capability("5.0.0"), xml, missing] {
            let (url, h) = server(vec![(200, cap.to_string())]).await;
            assert_eq!(
                FhirClient::test_client(&url)
                    .unwrap()
                    .read_bundle("Encounter")
                    .await
                    .unwrap_err(),
                InteropError::Unsupported
            );
            h.abort();
        }
    }
    #[tokio::test]
    async fn next_links_cannot_escape_origin_base_or_cycle() {
        for next in [
            "https://outside.invalid/fhir/Encounter",
            "/private/admin",
            "Encounter",
        ] {
            let (url, h) = server(vec![
                (200, capability("4.0.1").to_string()),
                (200, page(Some(next)).to_string()),
            ])
            .await;
            let expected = if next == "Encounter" {
                InteropError::Ambiguous
            } else {
                InteropError::Unresolved
            };
            assert_eq!(
                FhirClient::test_client(&url)
                    .unwrap()
                    .read_bundle("Encounter")
                    .await
                    .unwrap_err(),
                expected
            );
            h.abort();
        }
    }
    #[tokio::test]
    async fn http_errors_non_bundle_and_size_limit_are_reported_without_payload() {
        for response in [
            (302, "do not follow".to_owned()),
            (401, "PRIVATE_TOKEN".to_owned()),
            (200, "x".repeat(1_048_577)),
        ] {
            let (url, h) = server(vec![response]).await;
            let e = FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter")
                .await
                .unwrap_err();
            assert!(!e.to_string().contains("PRIVATE_TOKEN"));
            h.abort();
        }
        let (url, h) = server(vec![
            (200, capability("4.0.1").to_string()),
            (200, json!({"resourceType":"OperationOutcome"}).to_string()),
        ])
        .await;
        assert!(
            FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter")
                .await
                .is_err()
        );
        h.abort();
    }
    #[tokio::test]
    async fn redirects_are_not_followed_even_when_the_target_would_succeed() {
        let (url, h) = server(vec![
            (302, String::new()),
            (200, capability("4.0.1").to_string()),
            (200, page(None).to_string()),
        ])
        .await;
        assert_eq!(
            FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter")
                .await
                .unwrap_err(),
            InteropError::Remote
        );
        h.abort();
    }
    #[tokio::test]
    async fn page_and_entry_limits_are_enforced() {
        let mut responses = vec![(200, capability("4.0.1").to_string())];
        for i in 2..=5 {
            responses.push((200, page(Some(&format!("Encounter?page={i}"))).to_string()));
        }
        let (url, h) = server(responses).await;
        assert_eq!(
            FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter")
                .await
                .unwrap_err(),
            InteropError::Limit
        );
        h.abort();
        let mut first = page(Some("Encounter?page=2"));
        first["entry"] = json!(vec![
            json!({"resource":{"resourceType":"Patient","id":"fixture"}});
            1001
        ]);
        let mut second = first.clone();
        second["link"] = json!([]);
        let (url, h) = server(vec![
            (200, capability("4.0.1").to_string()),
            (200, first.to_string()),
            (200, second.to_string()),
        ])
        .await;
        assert_eq!(
            FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter")
                .await
                .unwrap_err(),
            InteropError::Limit
        );
        h.abort();
    }
    #[tokio::test]
    async fn a_constructed_client_makes_no_connection_until_explicitly_called() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client =
            FhirClient::test_client(&format!("http://{}/fhir/", listener.local_addr().unwrap()))
                .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn a_stalled_response_is_bounded_by_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/fhir/", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/fhir+json\r\nContent-Length: 100\r\n\r\n{").await.unwrap();
            tokio::time::sleep(Duration::from_secs(20)).await;
            drop(stream);
        });
        let result = tokio::time::timeout(
            Duration::from_secs(12),
            FhirClient::test_client(&url)
                .unwrap()
                .read_bundle("Encounter"),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), InteropError::Remote);
        handle.abort();
    }
}
