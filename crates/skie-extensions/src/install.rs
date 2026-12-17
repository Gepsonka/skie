//! Installing extensions: from a local folder or from an OCI image.
//!
//! Podman Desktop distributes extensions as OCI images that carry the extension under `/extension`
//! (a `package.json` plus its files). We pull the image through the engine, export it as an archive
//! with `podman save` semantics, and unpack the `extension/` tree of every layer, in order.

use std::{
    collections::HashMap,
    io::Read as _,
    path::{Component, Path, PathBuf},
};

use crate::manifest::{Kind, Manifest};

/// Folder name used for an extension inside the extensions directory.
#[must_use]
pub fn dir_name(manifest: &Manifest) -> String {
    manifest
        .id()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Checks that `src` holds a loadable extension and returns its manifest.
///
/// # Errors
///
/// Fails if `src/package.json` is missing or invalid (see [`Manifest::read`]) or the entry file
/// it names does not exist.
pub fn validate(src: &Path) -> Result<Manifest, String> {
    let manifest = Manifest::read(src)?;
    let entry = manifest.entry_path(src);
    if !entry.is_file() {
        let what = match manifest.kind() {
            Kind::JavaScript => "main",
            Kind::Wasm => "wasm",
        };
        return Err(format!("{what} file {} does not exist", entry.display()));
    }
    Ok(manifest)
}

/// Copies the extension in `src` into `extensions_dir`, replacing a previous version.
/// Returns the manifest and the destination folder.
///
/// # Errors
///
/// Fails if `src` does not validate, or creating `extensions_dir`, removing the previous
/// version, or copying the files fails (a partial copy is removed).
pub fn install_folder(extensions_dir: &Path, src: &Path) -> Result<(Manifest, PathBuf), String> {
    let manifest = validate(src)?;
    std::fs::create_dir_all(extensions_dir)
        .map_err(|e| format!("{}: {e}", extensions_dir.display()))?;
    let dest = extensions_dir.join(dir_name(&manifest));
    if same_dir(src, &dest) {
        return Ok((manifest, dest));
    }
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    }
    copy_tree(src, &dest).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&dest);
    })?;
    Ok((manifest, dest))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Recursive copy of regular files and directories. Symlinks and `.git` are skipped, so an
/// extension cannot smuggle in links that point outside its own folder.
fn copy_tree(src: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let target = dest.join(&name);
        if kind.is_dir() {
            if name != ".git" {
                copy_tree(&entry.path(), &target)?;
            }
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Removes an installed extension folder. `path` must be a direct child of `extensions_dir`.
///
/// # Errors
///
/// Fails if `path` is not a direct child of `extensions_dir` (or either cannot be resolved), or
/// deleting it fails.
pub fn uninstall(extensions_dir: &Path, path: &Path) -> Result<(), String> {
    let inside = match (path.canonicalize(), extensions_dir.canonicalize()) {
        (Ok(p), Ok(root)) => p.parent() == Some(root.as_path()),
        _ => false,
    };
    if !inside {
        return Err(format!(
            "{} is not inside the extensions directory",
            path.display()
        ));
    }
    std::fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
}

// ---- OCI images ----

/// Maximum size of any single extracted file (a guard against decompression bombs).
const MAX_FILE: u64 = 256 * 1024 * 1024;

type Files = HashMap<String, Vec<u8>>;

/// Unpacks the `extension/` tree of an image archive (`docker-archive` or `oci-archive`, as
/// produced by `podman save`) into `dest`. Layers are applied in order, honouring whiteouts.
///
/// # Errors
///
/// Fails if the archive or a layer is malformed or missing, a file exceeds the size limit,
/// writing to `dest` fails, or the result has no `package.json`.
pub fn extract_image_archive(archive: &[u8], dest: &Path) -> Result<(), String> {
    let files = read_tar(archive, |_| true)?;
    let layers = layer_names(&files)?;
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    for name in layers {
        let blob = files
            .get(&name)
            .ok_or_else(|| format!("layer {name} is missing from the archive"))?;
        let tar_bytes = decompress(blob)?;
        apply_layer(&tar_bytes, dest)?;
    }
    if !dest.join("package.json").is_file() {
        return Err(
            "the image has no /extension/package.json; is it a Podman Desktop extension image?"
                .into(),
        );
    }
    Ok(())
}

fn read_tar(bytes: &[u8], mut keep: impl FnMut(&str) -> bool) -> Result<Files, String> {
    let mut out = HashMap::new();
    let mut ar = tar::Archive::new(bytes);
    for entry in ar.entries().map_err(|e| format!("bad archive: {e}"))? {
        let mut entry = entry.map_err(|e| format!("bad archive: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_owned();
        if !keep(&path) {
            continue;
        }
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_FILE)
            .read_to_end(&mut data)
            .map_err(|e| format!("{path}: {e}"))?;
        out.insert(path, data);
    }
    Ok(out)
}

/// Layer blob names in order, from `manifest.json` (docker) or `index.json` (OCI layout).
#[allow(
    clippy::indexing_slicing,
    reason = "`serde_json::Value` indexing yields `Null` instead of panicking"
)]
fn layer_names(files: &Files) -> Result<Vec<String>, String> {
    if let Some(manifest) = files.get("manifest.json") {
        let v: serde_json::Value =
            serde_json::from_slice(manifest).map_err(|e| format!("manifest.json: {e}"))?;
        let layers = v
            .get(0)
            .and_then(|m| m.get("Layers"))
            .and_then(|l| l.as_array())
            .ok_or("manifest.json has no Layers")?;
        return Ok(layers
            .iter()
            .filter_map(|l| l.as_str().map(str::to_owned))
            .collect());
    }
    let blob = |digest: &str| format!("blobs/{}", digest.replacen(':', "/", 1));
    let index: serde_json::Value = serde_json::from_slice(
        files
            .get("index.json")
            .ok_or("not an image archive: no manifest.json or index.json")?,
    )
    .map_err(|e| format!("index.json: {e}"))?;
    let digest = index["manifests"][0]["digest"]
        .as_str()
        .ok_or("index.json has no manifests")?;
    let manifest: serde_json::Value = serde_json::from_slice(
        files
            .get(&blob(digest))
            .ok_or("the image manifest blob is missing")?,
    )
    .map_err(|e| format!("image manifest: {e}"))?;
    manifest["layers"]
        .as_array()
        .ok_or("image manifest has no layers")?
        .iter()
        .map(|l| {
            l["digest"]
                .as_str()
                .map(blob)
                .ok_or_else(|| "layer without a digest".to_owned())
        })
        .collect()
}

fn decompress(blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(blob)
            .take(4 * MAX_FILE)
            .read_to_end(&mut out)
            .map_err(|e| format!("bad gzip layer: {e}"))?;
        Ok(out)
    } else if blob.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let decoder = ruzstd::decoding::StreamingDecoder::new(blob)
            .map_err(|e| format!("bad zstd layer: {e}"))?;
        let mut out = Vec::new();
        // Same cap as gzip: a small, hostile layer must not inflate without bound.
        decoder
            .take(4 * MAX_FILE)
            .read_to_end(&mut out)
            .map_err(|e| format!("bad zstd layer: {e}"))?;
        Ok(out)
    } else {
        Ok(blob.to_vec())
    }
}

/// Applies the `extension/` part of one layer onto `dest`.
fn apply_layer(tar_bytes: &[u8], dest: &Path) -> Result<(), String> {
    let mut ar = tar::Archive::new(tar_bytes);
    for entry in ar.entries().map_err(|e| format!("bad layer: {e}"))? {
        let mut entry = entry.map_err(|e| format!("bad layer: {e}"))?;
        let raw = entry.path().map_err(|e| e.to_string())?.into_owned();
        let Some(rel) = safe_relative(&raw) else {
            continue;
        };
        let Ok(rel) = rel.strip_prefix("extension") else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let name = rel
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = dest.join(rel);
        if let Some(removed) = name.strip_prefix(".wh.") {
            // `.wh..wh..opq` (opaque dir) and plain whiteouts both delete what lower layers put there.
            if removed == ".wh..opq" {
                if let Some(parent) = target.parent() {
                    clear_dir(parent);
                }
            } else {
                let victim = target.with_file_name(removed);
                let _ = std::fs::remove_dir_all(&victim).or_else(|_| std::fs::remove_file(&victim));
            }
            continue;
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        } else if kind.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            let _ = std::fs::remove_file(&target);
            let mut data = Vec::new();
            entry
                .by_ref()
                .take(MAX_FILE)
                .read_to_end(&mut data)
                .map_err(|e| format!("{}: {e}", target.display()))?;
            std::fs::write(&target, data).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        // Symlinks, devices and the like are ignored on purpose.
    }
    Ok(())
}

fn clear_dir(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let _ = std::fs::remove_dir_all(&p).or_else(|_| std::fs::remove_file(&p));
        }
    }
}

/// `path` without `.`/leading `/`, or `None` when it tries to escape (`..`).
fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir | Component::RootDir => {}
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-install-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_ext(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(
            dir.join("package.json"),
            format!(
                r#"{{"name":"{name}","publisher":"acme","version":"1.0.0","main":"./main.js"}}"#
            ),
        )
        .unwrap();
        std::fs::write(dir.join("main.js"), "exports.activate = () => {};").unwrap();
        std::fs::write(dir.join("lib/util.js"), "// util").unwrap();
    }

    #[test]
    fn install_folder_copies_and_replaces() {
        let root = tmp("folder");
        let (src, exts) = (root.join("src"), root.join("exts"));
        write_ext(&src, "demo");
        let (m, dest) = install_folder(&exts, &src).unwrap();
        assert_eq!(m.id(), "acme.demo");
        assert_eq!(dest, exts.join("acme.demo"));
        assert!(dest.join("lib/util.js").is_file());

        // Re-installing replaces stale files.
        std::fs::write(dest.join("stale.txt"), "x").unwrap();
        install_folder(&exts, &src).unwrap();
        assert!(!dest.join("stale.txt").exists());

        // Installing the installed folder itself is a no-op, not a self-delete.
        install_folder(&exts, &dest).unwrap();
        assert!(dest.join("main.js").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn install_folder_rejects_missing_entry_points() {
        let root = tmp("missing");
        let src = root.join("src");
        write_ext(&src, "demo");
        std::fs::remove_file(src.join("main.js")).unwrap();
        let err = install_folder(&root.join("exts"), &src).unwrap_err();
        assert!(err.contains("main file"), "{err}");
        assert!(!root.join("exts/acme.demo").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn uninstall_only_touches_the_extensions_dir() {
        let root = tmp("uninstall");
        let (src, exts) = (root.join("src"), root.join("exts"));
        write_ext(&src, "demo");
        let (_, dest) = install_folder(&exts, &src).unwrap();
        assert!(uninstall(&exts, &src).is_err());
        assert!(src.exists());
        uninstall(&exts, &dest).unwrap();
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    // ---- image archives ----

    fn tar_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            // Write the name bytes directly: `set_path` refuses `..`, which a hostile archive can contain.
            h.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    const PKG: &[u8] = br#"{"name":"oci","publisher":"acme","version":"2.0.0","main":"./main.js"}"#;

    #[test]
    fn extracts_a_docker_archive() {
        let layer1 = tar_of(&[
            ("etc/os-release", b"noise"),
            ("extension/package.json", PKG),
            ("extension/main.js", b"old"),
            ("extension/gone.txt", b"x"),
        ]);
        let layer2 = tar_of(&[
            ("extension/main.js", b"exports.activate = () => {};"),
            ("extension/.wh.gone.txt", b""),
            ("../escape.txt", b"nope"),
        ]);
        let archive = tar_of(&[
            (
                "manifest.json",
                br#"[{"Layers":["l1/layer.tar","l2/layer.tar"]}]"#,
            ),
            ("l1/layer.tar", &layer1),
            ("l2/layer.tar", &layer2),
        ]);
        let dest = tmp("docker").join("out");
        extract_image_archive(&archive, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("main.js")).unwrap(),
            "exports.activate = () => {};"
        );
        assert!(!dest.join("gone.txt").exists(), "whiteout applied");
        assert!(!dest.parent().unwrap().join("escape.txt").exists());
        assert!(!dest.join("etc").exists());
        assert!(validate(&dest).is_ok());
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn extracts_an_oci_archive_with_gzip_layers() {
        let layer = gzip(&tar_of(&[
            ("extension/package.json", PKG),
            ("extension/main.js", b"exports.activate = () => {};"),
        ]));
        let archive = tar_of(&[
            ("index.json", br#"{"manifests":[{"digest":"sha256:aa"}]}"#),
            ("blobs/sha256/aa", br#"{"layers":[{"digest":"sha256:bb"}]}"#),
            ("blobs/sha256/bb", &layer),
        ]);
        let dest = tmp("oci").join("out");
        extract_image_archive(&archive, &dest).unwrap();
        assert!(dest.join("package.json").is_file());
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    fn zstd(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    #[test]
    fn extracts_oci_and_docker_archives_with_zstd_layers() {
        let layer = zstd(&tar_of(&[
            ("extension/package.json", PKG),
            ("extension/main.js", b"exports.activate = () => {};"),
        ]));
        assert!(layer.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]), "zstd magic");
        let oci = tar_of(&[
            ("index.json", br#"{"manifests":[{"digest":"sha256:aa"}]}"#),
            ("blobs/sha256/aa", br#"{"layers":[{"digest":"sha256:bb"}]}"#),
            ("blobs/sha256/bb", &layer),
        ]);
        let dest = tmp("zstd-oci").join("out");
        extract_image_archive(&oci, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("main.js")).unwrap(),
            "exports.activate = () => {};"
        );
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());

        // A zstd layer after a gzip one: mixed compression is legal.
        let base = gzip(&tar_of(&[
            ("extension/package.json", PKG),
            ("extension/main.js", b"old"),
        ]));
        let top = zstd(&tar_of(&[("extension/main.js", b"new")]));
        let docker = tar_of(&[
            (
                "manifest.json",
                br#"[{"Layers":["l1.tar.gz","l2.tar.zst"]}]"#,
            ),
            ("l1.tar.gz", &base),
            ("l2.tar.zst", &top),
        ]);
        let dest = tmp("zstd-docker").join("out");
        extract_image_archive(&docker, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("main.js")).unwrap(),
            "new"
        );
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn corrupt_zstd_layers_are_errors_not_panics() {
        let mut bad = vec![0x28, 0xb5, 0x2f, 0xfd];
        bad.extend_from_slice(b"definitely not a frame");
        let err = decompress(&bad).unwrap_err();
        assert!(err.contains("zstd"), "{err}");
        // Truncated real data fails cleanly too.
        let good = zstd(&vec![7_u8; 10_000]);
        assert!(decompress(&good[..good.len() / 2]).is_err());
    }

    #[test]
    fn images_without_an_extension_are_rejected() {
        let layer = tar_of(&[("bin/sh", b"x")]);
        let archive = tar_of(&[
            ("manifest.json", br#"[{"Layers":["l/layer.tar"]}]"#),
            ("l/layer.tar", &layer),
        ]);
        let dest = tmp("noext").join("out");
        let err = extract_image_archive(&archive, &dest).unwrap_err();
        assert!(err.contains("/extension/package.json"), "{err}");
        assert!(extract_image_archive(b"garbage", &dest).is_err());
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }
}
