use sigstore_verify::{
    IdentityMatcher, VerificationPolicy,
    trust_root::{SIGSTORE_PRODUCTION_TRUSTED_ROOT, TrustedRoot},
    types::{Bundle, Sha256Hash, SignatureContent, Statement},
};

use super::REPOSITORY;
const WORKFLOW: &str = ".github/workflows/release.yml";

fn msi_name(tag: &str) -> Option<String> {
    Some(format!("cfbrouter-{}-x64.msi", tag.strip_prefix('v')?))
}

/// GitHub attest-build-provenance v4 records `path.parse(file).base`.
/// Older bundles and checksums files may keep a relative or absolute path.
fn subject_is_msi(name: &str, expected: &str) -> bool {
    name == expected
        || name
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|base| base == expected)
}

fn matches_release(statement: &Statement, tag: &str, digest: Sha256Hash) -> bool {
    let build = &statement.predicate["buildDefinition"];
    let workflow = &build["externalParameters"]["workflow"];
    let Some(name) = msi_name(tag) else {
        return false;
    };
    statement.type_ == "https://in-toto.io/Statement/v1"
        && statement.predicate_type == "https://slsa.dev/provenance/v1"
        && build["buildType"] == "https://actions.github.io/buildtypes/workflow/v1"
        && workflow["repository"] == REPOSITORY
        && workflow["path"] == WORKFLOW
        && workflow["ref"] == format!("refs/tags/{tag}")
        && statement.subject.iter().any(|subject| {
            subject_is_msi(&subject.name, &name) && subject.digest.sha256 == Some(digest)
        })
}

fn parse_bundles(json: &str) -> Vec<Bundle> {
    if let Ok(bundle) = Bundle::from_json(json) {
        return vec![bundle];
    }
    json.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| Bundle::from_json(line).ok())
        .collect()
}

fn verified_bundle(tag: &str, digest: Sha256Hash, bundle: &Bundle) -> bool {
    let SignatureContent::DsseEnvelope(envelope) = &bundle.content else {
        return false;
    };
    let Ok(root) = TrustedRoot::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT) else {
        return false;
    };
    let source_ref = format!("refs/tags/{tag}");
    let identity = format!("{REPOSITORY}/{WORKFLOW}@{source_ref}");
    let policy = VerificationPolicy::new(
        IdentityMatcher::Uri(identity.clone()),
        "https://token.actions.githubusercontent.com",
    );
    // Default policy checks the signature, chain, SCT, signing time, log inclusion
    // and digest. A release has multiple subjects, so also bind the MSI name.
    let Ok(result) = sigstore_verify::verify(digest, bundle, &policy, &root) else {
        return false;
    };
    if !result.certificate_verified() || !result.tlog_verified() {
        return false;
    }
    let Some(cert) = result.certificate() else {
        return false;
    };
    cert.ci_claims.source_repository_uri.as_deref() == Some(REPOSITORY)
        && cert.ci_claims.source_repository_ref.as_deref() == Some(source_ref.as_str())
        && cert.ci_claims.runner_environment.as_deref() == Some("github-hosted")
        && cert.ci_claims.build_signer_uri.as_deref() == Some(identity.as_str())
        && serde_json::from_slice(envelope.payload.as_bytes())
            .is_ok_and(|statement| matches_release(&statement, tag, digest))
}

pub(super) fn verified(tag: &str, digest: Sha256Hash, json: &str) -> bool {
    parse_bundles(json)
        .iter()
        .any(|bundle| verified_bundle(tag, digest, bundle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sigstore_verify::crypto::{sha256, sha256_reader};

    fn statement(subjects: &serde_json::Value) -> Statement {
        serde_json::from_value(json!({
            "_type": "https://in-toto.io/Statement/v1",
            "predicateType": "https://slsa.dev/provenance/v1",
            "subject": subjects,
            "predicate":{"buildDefinition":{
                "buildType":"https://actions.github.io/buildtypes/workflow/v1",
                "externalParameters":{"workflow":{
                    "repository":REPOSITORY, "ref":"refs/tags/v1.0.0", "path":WORKFLOW
                }}
            }}
        }))
        .unwrap()
    }

    #[test]
    fn binds_msi_name_and_digest_to_one_subject_and_workflow() {
        let digest = sha256(b"installer");
        let body = statement(&json!([
            {"name":"cfbrouter-1.0.0-x64.msi", "digest":{"sha256":digest.to_hex()}},
            {"name":"other.exe", "digest":{"sha256":sha256(b"other").to_hex()}}
        ]));
        assert!(matches_release(&body, "v1.0.0", digest));
        assert!(!matches_release(&body, "v1.0.1", digest));
        assert!(!matches_release(&body, "v1.0.0", sha256(b"other")));
        assert!(!verified(
            "v1.0.0",
            digest,
            &serde_json::to_string(&body).unwrap()
        ));
        let mut broken = body;
        for field in ["repository", "path", "ref"] {
            let workflow =
                &mut broken.predicate["buildDefinition"]["externalParameters"]["workflow"];
            let previous = workflow[field].take();
            assert!(!matches_release(&broken, "v1.0.0", digest));
            broken.predicate["buildDefinition"]["externalParameters"]["workflow"][field] = previous;
        }
    }

    #[test]
    fn accepts_basename_or_path_subject_among_many() {
        let digest = sha256(b"installer");
        let other = sha256(b"other").to_hex();
        for name in [
            "cfbrouter-1.0.0-x64.msi",
            "dist/cfbrouter-1.0.0-x64.msi",
            r"dist\cfbrouter-1.0.0-x64.msi",
            "./cfbrouter-1.0.0-x64.msi",
        ] {
            let body = statement(&json!([
                {"name":"SHA256SUMS", "digest":{"sha256": other}},
                {"name": name, "digest":{"sha256": digest.to_hex()}},
                {"name":"cfbrouter-1.0.0-setup-x64.exe", "digest":{"sha256": other}}
            ]));
            assert!(matches_release(&body, "v1.0.0", digest), "{name}");
        }
        let mismatched = statement(&json!([
            {"name":"dist/cfbrouter-1.0.0-x64.msi", "digest":{"sha256": other}},
            {"name":"cfbrouter-1.0.0-x64.msi.bak", "digest":{"sha256": digest.to_hex()}}
        ]));
        assert!(!matches_release(&mismatched, "v1.0.0", digest));
        assert!(!subject_is_msi(
            "cfbrouter-1.0.0-x64.msi.exe",
            "cfbrouter-1.0.0-x64.msi"
        ));
    }

    #[test]
    fn parses_detached_bundle_json_and_jsonl() {
        let bundle = json!({
            "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
            "verificationMaterial": {
                "certificate": {"rawBytes": ""},
                "tlogEntries": [],
                "timestampVerificationData": {}
            },
            "dsseEnvelope": {
                "payload": "",
                "payloadType": "application/vnd.in-toto+json",
                "signatures": [{"sig": ""}]
            }
        });
        let pretty = serde_json::to_string_pretty(&bundle).unwrap();
        assert_eq!(parse_bundles(&pretty).len(), 1);
        let jsonl = format!("{bundle}\n{bundle}\n");
        assert_eq!(parse_bundles(&jsonl).len(), 2);
        assert_eq!(parse_bundles("{").len(), 0);
    }

    #[test]
    #[ignore = "set CFBROUTER_TEST_TAG and CFBROUTER_TEST_DIST to downloaded release assets"]
    fn verify_release_assets() {
        let tag = std::env::var("CFBROUTER_TEST_TAG").unwrap();
        let dir = std::path::PathBuf::from(std::env::var_os("CFBROUTER_TEST_DIST").unwrap());
        let file =
            std::fs::File::open(dir.join(format!("cfbrouter-{}-x64.msi", &tag[1..]))).unwrap();
        let bundle = std::fs::read_to_string(dir.join("cfbrouter.sigstore.json")).unwrap();
        let digest = sha256_reader(file).unwrap();
        assert!(verified(&tag, digest, &bundle));
        assert!(!verified(&tag, sha256(b"changed"), &bundle));
        assert!(!verified("v0.0.0", digest, &bundle));
    }
}
