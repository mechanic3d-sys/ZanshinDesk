// Compiles the backend server URL into the Windows Host binary so the user is
// never asked for a server address.
//
// The single source of truth is the `ZANSHIN_SERVER_URL` environment variable
// (for example set in CI or a local `.cargo/config.toml`). When it is not set,
// the production backend is used. Release builds refuse anything that is not a
// bare HTTPS origin, and refuse localhost / loopback hosts, so a misconfigured
// build can never ship pointing at a development server.

use std::env;

const PRODUCTION_SERVER_URL: &str = "https://zanshindesk.onrender.com";

fn is_loopback(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(&host);
    bare.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback() || ip.is_unspecified())
        .unwrap_or(false)
}

/// Validates a configured origin and returns its normalized form (lowercase
/// scheme and authority, no trailing slash). Deliberately dependency-free: the
/// build script must not pull extra crates into the Tauri build.
fn validate(configured: &str, release: bool) -> Result<String, String> {
    let raw = configured.trim();
    let candidate = if raw.is_empty() {
        PRODUCTION_SERVER_URL
    } else {
        raw
    };
    let lower = candidate.to_ascii_lowercase();
    let (scheme, rest) = if let Some(rest) = lower.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = lower.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err(format!(
            "ZANSHIN_SERVER_URL must start with http:// or https://: {candidate:?}"
        ));
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    if !tail.is_empty() && tail != "/" {
        return Err(format!(
            "ZANSHIN_SERVER_URL must be a bare origin without path/query: {candidate:?}"
        ));
    }
    if authority.is_empty() || authority.contains('@') {
        return Err(format!(
            "ZANSHIN_SERVER_URL must contain only a host (no credentials): {candidate:?}"
        ));
    }

    let host = if let Some(inner) = authority.strip_prefix('[') {
        match inner.find(']') {
            Some(end) => {
                let port_part = &inner[end + 1..];
                if !port_part.is_empty() && !port_part.starts_with(':') {
                    return Err(format!(
                        "ZANSHIN_SERVER_URL has an invalid host: {candidate:?}"
                    ));
                }
                &authority[..end + 2]
            }
            None => {
                return Err(format!(
                    "ZANSHIN_SERVER_URL has an invalid host: {candidate:?}"
                ))
            }
        }
    } else if let Some(colon) = authority.rfind(':') {
        &authority[..colon]
    } else {
        authority
    };
    if host.is_empty() {
        return Err(format!("ZANSHIN_SERVER_URL has no host: {candidate:?}"));
    }
    if let Some(colon) = authority.rfind(':') {
        let port = &authority[colon + 1..];
        if !port.is_empty() && !port.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "ZANSHIN_SERVER_URL has an invalid port: {candidate:?}"
            ));
        }
    }
    if release {
        if scheme != "https" {
            return Err(format!(
                "Release builds require an HTTPS ZANSHIN_SERVER_URL, got: {candidate:?}"
            ));
        }
        if is_loopback(host) {
            return Err(format!(
                "Release builds must not use a loopback ZANSHIN_SERVER_URL: {candidate:?}"
            ));
        }
    }
    Ok(format!("{scheme}://{authority}"))
}

fn main() {
    println!("cargo:rerun-if-env-changed=ZANSHIN_SERVER_URL");
    println!("cargo:rerun-if-changed=build.rs");

    let configured = env::var("ZANSHIN_SERVER_URL").unwrap_or_default();
    // Cargo sets PROFILE for the selected build profile ("release" in release).
    let release = env::var("PROFILE").map(|p| p == "release").unwrap_or(false);

    let server = match validate(&configured, release) {
        Ok(server) => server,
        Err(message) => {
            // Fail the build loudly instead of silently embedding a wrong URL.
            panic!("{message}");
        }
    };
    println!("cargo:rustc-env=ZANSHIN_SERVER_URL={server}");

    tauri_build::build()
}
