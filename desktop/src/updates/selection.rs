//! Select a Windows desktop update from GitHub releases for cfbrouter.

use semver::Version;
use serde_json::Value;

const DOWNLOAD_URL_PREFIX: &str = "https://github.com/cofob/cfbrouter/releases/download/";

/// Choose the highest eligible release newer than `current`.
///
/// Returns the selected tag (including the leading `v`) and its MSI
/// `browser_download_url`. Stable clients are offered only newer stable
/// releases. Release-candidate clients are offered newer RCs or stables.
#[must_use]
pub(super) fn select(current: &str, releases: &[Value]) -> Option<(String, String)> {
    let current = parse_strict_version(current.strip_prefix('v').unwrap_or(current))?;
    releases
        .iter()
        .filter_map(candidate_from_release)
        .filter(|(version, _, _)| {
            version > &current && (version.pre.is_empty() || !current.pre.is_empty())
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, tag, url)| (tag, url))
}

fn parse_strict_version(body: &str) -> Option<Version> {
    let version = Version::parse(body).ok()?;
    if !version.build.is_empty() {
        return None;
    }
    if !version.pre.is_empty() {
        let rc = version.pre.strip_prefix("rc.")?.parse::<u64>().ok()?;
        if rc == 0 {
            return None;
        }
    }
    Some(version)
}

fn candidate_from_release(release: &Value) -> Option<(Version, String, String)> {
    if release.get("draft")?.as_bool()? {
        return None;
    }

    let tag = release.get("tag_name")?.as_str()?;
    let version = parse_strict_version(tag.strip_prefix('v')?)?;
    let flagged_prerelease = release.get("prerelease")?.as_bool()?;
    if flagged_prerelease == version.pre.is_empty() {
        return None;
    }

    let version_without_v = tag.strip_prefix('v')?;
    let expected_name = format!("cfbrouter-{version_without_v}-x64.msi");
    let expected_url = format!("{DOWNLOAD_URL_PREFIX}{tag}/{expected_name}");

    let assets = release.get("assets")?.as_array()?;
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str);
        let url = asset.get("browser_download_url").and_then(Value::as_str);
        if name == Some(expected_name.as_str()) && url == Some(expected_url.as_str()) {
            return Some((version, tag.to_owned(), expected_url));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::select;
    use serde_json::{Value, json};

    fn asset(tag: &str) -> Value {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let name = format!("cfbrouter-{version}-x64.msi");
        json!({
            "name": name,
            "browser_download_url": format!(
                "https://github.com/cofob/cfbrouter/releases/download/{tag}/{name}"
            ),
        })
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Value {
        json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "assets": [asset(tag)],
        })
    }

    fn stable(tag: &str) -> Value {
        release(tag, false, false)
    }

    fn rc(tag: &str) -> Value {
        release(tag, false, true)
    }

    #[test]
    fn empty_releases_returns_none() {
        assert_eq!(select("1.0.0", &[]), None);
    }

    #[test]
    fn invalid_current_returns_none() {
        let releases = [stable("v1.0.1")];
        assert_eq!(select("not-a-version", &releases), None);
        assert_eq!(select("1.0", &releases), None);
        assert_eq!(select("v1.0.0-beta.1", &releases), None);
        assert_eq!(select("1.0.0+build", &releases), None);
    }

    #[test]
    fn current_may_include_v_prefix() {
        let releases = [stable("v1.2.4")];
        let expected = Some((
            "v1.2.4".to_owned(),
            "https://github.com/cofob/cfbrouter/releases/download/v1.2.4/cfbrouter-1.2.4-x64.msi"
                .to_owned(),
        ));
        assert_eq!(select("v1.2.3", &releases), expected);
        assert_eq!(select("1.2.3", &releases), expected);
    }

    #[test]
    fn stable_client_gets_newer_stable_only() {
        let releases = [rc("v1.3.0-rc.1"), stable("v1.2.4"), stable("v1.2.3")];
        assert_eq!(
            select("v1.2.3", &releases),
            Some((
                "v1.2.4".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.2.4/cfbrouter-1.2.4-x64.msi"
                    .to_owned(),
            ))
        );
    }

    #[test]
    fn stable_client_ignores_newer_rc_when_no_stable_exists() {
        let releases = [rc("v1.3.0-rc.2")];
        assert_eq!(select("1.2.3", &releases), None);
    }

    #[test]
    fn rc_client_gets_newer_rc() {
        let releases = [rc("v1.2.3-rc.1"), rc("v1.2.3-rc.3"), rc("v1.2.3-rc.2")];
        assert_eq!(
            select("v1.2.3-rc.1", &releases),
            Some((
                "v1.2.3-rc.3".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.2.3-rc.3/cfbrouter-1.2.3-rc.3-x64.msi"
                    .to_owned(),
            ))
        );
    }

    #[test]
    fn rc_client_gets_stable_when_it_is_highest() {
        let releases = [rc("v1.2.3-rc.2"), stable("v1.2.3"), rc("v1.2.4-rc.1")];
        assert_eq!(
            select("1.2.3-rc.1", &releases),
            Some((
                "v1.2.4-rc.1".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.2.4-rc.1/cfbrouter-1.2.4-rc.1-x64.msi"
                    .to_owned(),
            ))
        );

        let releases = [rc("v1.2.3-rc.2"), stable("v1.2.3")];
        assert_eq!(
            select("v1.2.3-rc.1", &releases),
            Some((
                "v1.2.3".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.2.3/cfbrouter-1.2.3-x64.msi"
                    .to_owned(),
            ))
        );
    }

    #[test]
    fn chooses_highest_even_when_unordered() {
        let releases = [
            stable("v1.0.1"),
            stable("v2.0.0"),
            stable("v1.9.9"),
            stable("v1.2.0"),
        ];
        assert_eq!(
            select("v1.0.0", &releases),
            Some((
                "v2.0.0".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v2.0.0/cfbrouter-2.0.0-x64.msi"
                    .to_owned(),
            ))
        );
    }

    #[test]
    fn skips_drafts() {
        let releases = [release("v1.0.1", true, false), stable("v1.0.0")];
        assert_eq!(select("v1.0.0", &releases), None);

        let releases = [release("v1.0.2", true, false), stable("v1.0.1")];
        assert_eq!(
            select("v1.0.0", &releases),
            Some((
                "v1.0.1".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.0.1/cfbrouter-1.0.1-x64.msi"
                    .to_owned(),
            ))
        );
    }

    #[test]
    fn skips_inconsistent_prerelease_flag() {
        let releases = [
            release("v1.1.0", false, true),
            release("v1.1.0-rc.1", false, false),
            stable("v1.0.1"),
        ];
        assert_eq!(
            select("v1.0.0", &releases),
            Some((
                "v1.0.1".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.0.1/cfbrouter-1.0.1-x64.msi"
                    .to_owned(),
            ))
        );
        assert_eq!(
            select("v1.0.1-rc.1", &[release("v1.1.0-rc.1", false, false)]),
            None
        );
    }

    #[test]
    fn rejects_non_strict_tags() {
        let releases = [
            stable("1.0.1"),
            stable("v1.0.1-beta.1"),
            stable("v1.0.1-rc.1.2"),
            stable("v01.0.1"),
            stable("v1.0.1+meta"),
            json!({
                "tag_name": "v1.0.1-rc.01",
                "draft": false,
                "prerelease": true,
                "assets": [asset("v1.0.1-rc.01")],
            }),
        ];
        assert_eq!(select("v1.0.0", &releases), None);
        assert_eq!(select("v1.0.0-rc.1", &releases), None);
    }

    #[test]
    fn requires_exact_asset_name_and_url() {
        let wrong_name = json!({
            "tag_name": "v1.0.1",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "cfbrouter-1.0.1-x86.msi",
                "browser_download_url": "https://github.com/cofob/cfbrouter/releases/download/v1.0.1/cfbrouter-1.0.1-x86.msi",
            }],
        });
        let wrong_url = json!({
            "tag_name": "v1.0.1",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "cfbrouter-1.0.1-x64.msi",
                "browser_download_url": "https://example.com/cfbrouter-1.0.1-x64.msi",
            }],
        });
        assert_eq!(select("v1.0.0", &[wrong_name, wrong_url]), None);
    }

    #[test]
    fn does_not_offer_same_or_older_version() {
        let releases = [stable("v1.0.0"), stable("v0.9.9")];
        assert_eq!(select("v1.0.0", &releases), None);
        assert_eq!(
            select("v1.0.0-rc.2", &[rc("v1.0.0-rc.2"), rc("v1.0.0-rc.1")]),
            None
        );
    }

    #[test]
    fn skips_releases_missing_required_fields() {
        let releases = [
            json!({"tag_name": "v1.0.1", "prerelease": false, "assets": [asset("v1.0.1")]}),
            json!({"tag_name": "v1.0.1", "draft": false, "assets": [asset("v1.0.1")]}),
            json!({"draft": false, "prerelease": false, "assets": [asset("v1.0.1")]}),
            json!({"tag_name": "v1.0.1", "draft": false, "prerelease": false}),
        ];
        assert_eq!(select("v1.0.0", &releases), None);
    }

    #[test]
    fn rc_numeric_identifiers_compare_numerically() {
        let releases = [rc("v1.0.0-rc.2"), rc("v1.0.0-rc.10")];
        assert_eq!(
            select("v1.0.0-rc.2", &releases),
            Some((
                "v1.0.0-rc.10".to_owned(),
                "https://github.com/cofob/cfbrouter/releases/download/v1.0.0-rc.10/cfbrouter-1.0.0-rc.10-x64.msi"
                    .to_owned(),
            ))
        );
    }
}
