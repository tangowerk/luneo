//! A provider's model ids (`GET …/models`; Claude Code: its aliases).

use std::time::Duration;

use serde_json::Value as Json;

use crate::mind::Provider;
use crate::{claude, secret};

pub fn list(name: &str, p: &Provider) -> Result<Vec<String>, String> {
    if p.kind == claude::KIND {
        return Ok(vec!["sonnet".into(), "opus".into(), "haiku".into()]);
    }
    let key = if p.key { secret::lookup(name)? } else { None };
    let base = p.url.trim_end_matches('/');
    let anthropic = p.kind == "anthropic";
    let url = if anthropic { format!("{base}/v1/models?limit=100") } else { format!("{base}/models") };
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        // ureq never picks the provider by itself: without this an https URL panics.
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut r = agent.get(&url);
    if let Some(k) = &key {
        r = if anthropic { r.header("x-api-key", k).header("anthropic-version", "2023-06-01") } else { r.header("authorization", &format!("Bearer {k}")) };
    }
    let resp = r.call().map_err(|e| format!("{e}"))?;
    let status = resp.status().as_u16();
    let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    if status == 401 || status == 403 {
        return Err(if key.is_none() { "needs an API key (k)".into() } else { "the key was refused".into() });
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let v: Json = serde_json::from_str(&text).map_err(|_| "no model list in the answer".to_string())?;
    let ids = v["data"].as_array().or(v["models"].as_array()).into_iter().flatten().filter_map(|m| m["id"].as_str().or(m["name"].as_str()));
    let mut ids: Vec<String> = ids.map(|s| s.trim_start_matches("models/").to_string()).collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() { Err("the provider lists no models".into()) } else { Ok(ids) }
}
