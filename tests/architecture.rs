//! Architecture rules: the decisions stay free of I/O and of adapter types.

use std::fs;
use std::path::Path;

const FORBIDDEN_IN_DOMAIN: &[&str] = &[
    "reqwest",
    "kube",
    "k8s_openapi",
    "axum",
    "tokio",
    "prometheus_client",
    "tracing",
    "toml",
    "std::fs",
    "std::env",
    "std::net::Tcp",
    "std::net::Udp",
    "SystemTime",
    "Instant",
    "crate::adapters",
    "crate::app",
    "crate::ports",
];
const FORBIDDEN_IN_APP: &[&str] = &[
    "reqwest",
    "kube",
    "k8s_openapi",
    "axum",
    "prometheus_client",
    "toml",
    "std::fs",
    "std::env",
    "crate::adapters",
];

fn sources(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "rs") {
            out.push((p.display().to_string(), fs::read_to_string(&p).unwrap()));
        }
    }
    out
}

fn code_only(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn check(files: &[(String, String)], forbidden: &[&str]) {
    for (path, text) in files {
        let code = code_only(text);
        for f in forbidden {
            assert!(!code.contains(f), "{path} uses {f}");
        }
    }
}

#[test]
fn domain_is_pure() {
    check(&sources(Path::new("src/domain")), FORBIDDEN_IN_DOMAIN);
}

#[test]
fn use_case_knows_only_ports_and_domain() {
    let app = vec![(
        "src/app.rs".to_string(),
        fs::read_to_string("src/app.rs").unwrap(),
    )];
    // Tests inside app.rs use tokio's test macro; only the production part is checked.
    let production: Vec<(String, String)> = app
        .into_iter()
        .map(|(p, t)| {
            (
                p,
                t.split("#[cfg(test)]")
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    check(&production, FORBIDDEN_IN_APP);
}
