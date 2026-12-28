//! Extensions that look for problems in images, exercised through the public extension API.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion is the failure report"
)]

use std::{fs, path::Path, sync::Arc};

use skie_extensions::{ExtensionHost, ImageReport, image_checkers};
use skie_podman::models::Image;

fn start(test: &str, sources: &[(&str, &str)]) -> ExtensionHost {
    let dir = std::env::temp_dir().join(format!("skie-checks-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for (name, source) in sources {
        write_extension(&dir, name, source);
    }
    ExtensionHost::start(dir, Arc::new(|| None)).0
}

fn write_extension(root: &Path, name: &str, source: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"{{"name":"{name}","displayName":"The {name}","publisher":"acme","version":"1.0.0","main":"main.js"}}"#
    );
    fs::write(dir.join("package.json"), manifest).unwrap();
    fs::write(dir.join("main.js"), source).unwrap();
}

fn image() -> Image {
    Image {
        id: "sha256:abc".to_owned(),
        repo_tags: vec!["docker.io/library/web:latest".to_owned()],
        size: 42,
        ..Image::default()
    }
}

fn labels(host: &ExtensionHost) -> Vec<String> {
    image_checkers(&host.list())
        .into_iter()
        .map(|checker| checker.label)
        .collect()
}

const TAGS: &str = "
const api = require('@podman-desktop/api');
exports.activate = (context) => {
  context.subscriptions.push(
    api.imageChecker.registerImageCheckerProvider({
      async check(image, token) {
        if (token.isCancellationRequested) return undefined;
        token.onCancellationRequested(() => {}).dispose();
        return { checks: [
          { name: 'Named', status: image.RepoTags.length ? 'success' : 'failed' },
          { name: 'Pinned', status: 'failed', severity: 'medium',
            markdownDescription: image.RepoTags[0] + ' of ' + image.engineId + ' has ' + image.Size + ' bytes' },
        ] };
      },
    }, { label: 'Tags' }),
  );
};
";

#[test]
fn every_checker_has_its_say() {
    let host = start(
        "say",
        &[
            ("a-tags", TAGS),
            (
                "b-silent",
                "exports.activate = () => require('@podman-desktop/api').imageChecker
               .registerImageCheckerProvider({ check: () => undefined });",
            ),
            (
                "c-broken",
                "exports.activate = () => require('@podman-desktop/api').imageChecker
               .registerImageCheckerProvider({ check() { throw new Error('no database'); } });",
            ),
            (
                "d-stuck",
                "exports.activate = () => require('@podman-desktop/api').imageChecker
               .registerImageCheckerProvider({ check: () => new Promise(() => {}) });",
            ),
            ("e-other", "exports.activate = () => {};"),
        ],
    );
    assert_eq!(
        labels(&host),
        ["Tags", "The b-silent", "The c-broken", "The d-stuck"],
        "without a label a checker goes by its extension's name"
    );

    let reports = host.check_image(&image());
    let [tags, silent, broken, stuck] = reports.as_slice() else {
        panic!("{reports:?}");
    };
    let found = tags.result.as_ref().unwrap();
    assert_eq!(found[0].name, "Pinned", "what is wrong comes first");
    assert_eq!(
        found[0].description,
        "docker.io/library/web:latest of podman has 42 bytes"
    );
    assert!(found[1].passed);
    assert_eq!(silent.result, Ok(Vec::new()));
    let failed = |report: &ImageReport| report.result.clone().unwrap_err();
    assert!(failed(broken).contains("no database"));
    assert!(failed(stuck).contains("did not finish"));

    // One that never answers does not stop the others the next time either.
    assert_eq!(host.check_image(&image()), reports);
}

#[test]
fn a_checker_goes_with_its_extension() {
    let host = start("goes", &[("tags", TAGS)]);
    assert_eq!(labels(&host), ["Tags"]);
    host.set_enabled("acme.tags", false).unwrap();
    assert!(labels(&host).is_empty());
    assert!(host.check_image(&image()).is_empty());
    host.set_enabled("acme.tags", true).unwrap();
    assert_eq!(host.check_image(&image()).len(), 1);
}

#[test]
fn what_cannot_check_is_refused() {
    let host = start(
        "refused",
        &[(
            "wrong",
            "exports.activate = () => require('@podman-desktop/api').imageChecker
           .registerImageCheckerProvider({});",
        )],
    );
    let state = format!("{:?}", host.list()[0].state);
    assert!(state.contains("needs a check function"), "{state}");
    assert!(labels(&host).is_empty());
}
