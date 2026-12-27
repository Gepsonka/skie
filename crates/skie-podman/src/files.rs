//! Copying files between this computer and a container, running or not (`podman cp`).

use std::{
    fmt,
    fs::{self, File},
    io::{self, Seek as _, SeekFrom, Write as _},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;

use crate::{
    Client,
    client::{API_PREFIX, url_encode},
    error::{Error, Result},
};

/// Where Podman describes the path, as base64 of JSON.
const STAT_HEADER: &str = "X-Docker-Container-Path-Stat";

/// What a copy did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copied {
    /// What was copied, by name.
    pub name: String,
    /// The folder it is in now.
    pub folder: String,
    /// How many files that was, links included.
    pub files: u64,
    /// Sockets, devices and the like, which cannot be copied.
    pub skipped: u64,
}

impl fmt::Display for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let files = |n: u64| format!("{n} file{}", if n == 1 { "" } else { "s" });
        write!(
            f,
            "Copied {} ({}) to {}",
            self.name,
            files(self.files),
            self.folder
        )?;
        if self.skipped > 0 {
            write!(
                f,
                "; {} could not be copied (sockets, devices or links)",
                files(self.skipped)
            )?;
        }
        Ok(())
    }
}

/// What Podman says about a path in a container.
#[derive(Deserialize)]
struct Stat {
    #[serde(rename = "isDir", default)]
    is_dir: bool,
}

impl Client {
    /// Copies the file or folder at `path` in a container into `folder` on this computer. Links
    /// stay links.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` is not absolute or names no file, `folder` already has something
    /// with that name, the Podman socket cannot be reached, Podman answers with a non-2xx status,
    /// or the files cannot be written. Nothing is left in `folder` then.
    pub fn copy_out(&self, id: &str, path: &str, folder: &Path) -> Result<Copied> {
        let path = absolute(path)?;
        let name = match path.rsplit('/').next() {
            None | Some("" | "." | "..") => {
                return Err(Error::Invalid(
                    "Name one file or folder in the container, such as /etc/hosts".into(),
                ));
            }
            Some(name) => name,
        };
        if !folder.is_dir() {
            return Err(Error::Invalid(format!(
                "{} is not a folder",
                folder.display()
            )));
        }
        let taken = |to: &Path| {
            if to.symlink_metadata().is_ok() {
                Err(Error::Invalid(format!("{} already exists", to.display())))
            } else {
                Ok(())
            }
        };
        taken(&folder.join(name))?;
        let write_error =
            |e: io::Error| Error::Invalid(format!("Couldn't write to {}: {e}", folder.display()));
        // On the same disk, so that what is complete can be moved in place at once.
        let staging = tempfile::Builder::new()
            .prefix(".skie-copy-")
            .tempdir_in(folder)
            .map_err(write_error)?;
        let archive = staging.path().join("archive");
        self.download(&archive_target(id, path), &archive)
            .map_err(|e| missing(e, path))?;
        let files = staging.path().join("files");
        fs::create_dir(&files).map_err(write_error)?;
        let mut copied = unpack(&archive, &files).map_err(write_error)?;
        let first = fs::read_dir(&files)
            .map_err(write_error)?
            .next()
            .transpose()
            .map_err(write_error)?
            .ok_or_else(|| Error::Invalid(format!("{path} is not a file or folder")))?;
        let to = folder.join(first.file_name());
        taken(&to)?;
        fs::rename(first.path(), &to).map_err(write_error)?;
        name.clone_into(&mut copied.name);
        copied.folder = folder.display().to_string();
        Ok(copied)
    }

    /// Copies a file or folder from this computer into the existing `folder` of a container, where
    /// it belongs to the container's user. If something there has its name, that is an error,
    /// unless `replace` is set: then files with the same names are replaced, and others stay.
    ///
    /// # Errors
    ///
    /// Returns an error if `local` cannot be read, `folder` is not an absolute path of a folder in
    /// the container, the name is taken, the Podman socket cannot be reached, or Podman answers
    /// with a non-2xx status.
    pub fn copy_in(&self, id: &str, local: &Path, folder: &str, replace: bool) -> Result<Copied> {
        let folder = absolute(folder)?;
        let read_error =
            |e: io::Error| Error::Invalid(format!("Couldn't read {}: {e}", local.display()));
        let name = local
            .file_name()
            .ok_or_else(|| Error::Invalid(format!("{} has no name", local.display())))?
            .to_string_lossy()
            .into_owned();
        fs::metadata(local).map_err(read_error)?;
        // Podman would make a missing folder, which hides typing errors.
        match self.stat(id, folder)? {
            Some(stat) if stat.is_dir => {}
            Some(_) => return Err(Error::Invalid(format!("{folder} is not a folder"))),
            None => {
                return Err(Error::Invalid(format!(
                    "There is no folder {folder} in the container"
                )));
            }
        }
        let to = format!("{}/{name}", folder.trim_end_matches('/'));
        if !replace && self.stat(id, &to)?.is_some() {
            return Err(Error::Invalid(format!(
                "{to} already exists in the container"
            )));
        }
        let mut file = tempfile::tempfile().map_err(read_error)?;
        let mut copied = pack(local, &name, &file).map_err(read_error)?;
        let len = file.seek(SeekFrom::End(0)).map_err(read_error)?;
        file.seek(SeekFrom::Start(0)).map_err(read_error)?;
        self.send_tar("PUT", &archive_target(id, folder), file, len)?;
        copied.name = name;
        folder.clone_into(&mut copied.folder);
        Ok(copied)
    }

    /// What is at `path` in a container; `None` if nothing is.
    fn stat(&self, id: &str, path: &str) -> Result<Option<Stat>> {
        let target = format!(
            "/libpod/containers/{}/archive?path={}",
            url_encode(id),
            url_encode(path)
        );
        let response = match self.send("HEAD", &target, None) {
            Ok(response) => response,
            // An answer to HEAD has no body to say what is missing; copying names the container.
            Err(Error::Api { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let unreadable = || Error::Protocol(format!("no description of {path}"));
        let encoded = response.header(STAT_HEADER).ok_or_else(unreadable)?;
        let json = STANDARD.decode(encoded).map_err(|_err| unreadable())?;
        Ok(Some(serde_json::from_slice(&json)?))
    }
}

fn archive_target(id: &str, path: &str) -> String {
    format!(
        "{API_PREFIX}/libpod/containers/{}/archive?path={}",
        url_encode(id),
        url_encode(path)
    )
}

/// The path without what surrounds it. A relative one would depend on the image.
fn absolute(path: &str) -> Result<&str> {
    let path = path.trim();
    if !path.starts_with('/') {
        return Err(Error::Invalid(
            "The path in the container must start with /".into(),
        ));
    }
    Ok(match path.trim_end_matches('/') {
        "" => "/",
        path => path,
    })
}

fn missing(error: Error, path: &str) -> Error {
    match error {
        Error::Api {
            status: 404,
            message,
        } if message.contains("no such file") => {
            Error::Invalid(format!("There is no {path} in the container"))
        }
        other => other,
    }
}

/// Unpacks what a container sent. The container decides what is in there, so nothing may end up
/// outside `folder`, which `unpack_in` sees to.
fn unpack(archive: &Path, folder: &Path) -> io::Result<Copied> {
    let mut copied = Copied::default();
    let mut archive = tar::Archive::new(File::open(archive)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let link = kind.is_symlink() || kind.is_hard_link();
        if !(kind.is_file() || kind.is_dir() || link) {
            copied.skipped += 1;
            continue;
        }
        #[cfg(unix)]
        let path = entry.path()?.into_owned();
        match entry.unpack_in(folder) {
            Ok(true) if kind.is_dir() => {
                #[cfg(unix)]
                open_folder(&folder.join(path))?;
            }
            Ok(true) => copied.files += 1,
            Ok(false) => copied.skipped += 1,
            // Windows lets only some users make links.
            Err(_) if link => copied.skipped += 1,
            Err(e) => return Err(e),
        }
    }
    Ok(copied)
}

/// Lets the user write in a folder that was read-only in the container: the next files go there,
/// and it could not be moved or deleted either.
#[cfg(unix)]
fn open_folder(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let found = folder.symlink_metadata()?;
    let mode = found.permissions().mode();
    if found.is_dir() && mode & 0o700 != 0o700 {
        fs::set_permissions(folder, fs::Permissions::from_mode(mode | 0o700))?;
    }
    Ok(())
}

/// Packs a file or folder under `name`.
fn pack(local: &Path, name: &str, out: &File) -> io::Result<Copied> {
    let mut copied = Copied::default();
    let mut builder = tar::Builder::new(io::BufWriter::new(out));
    builder.follow_symlinks(false);
    // What the user picked may be a link itself; they mean what it leads to.
    let local = fs::canonicalize(local)?;
    pack_entry(&mut builder, &local, Path::new(name), &mut copied)?;
    builder.into_inner()?.flush()?;
    Ok(copied)
}

fn pack_entry<W: io::Write>(
    builder: &mut tar::Builder<W>,
    local: &Path,
    name: &Path,
    copied: &mut Copied,
) -> io::Result<()> {
    let kind = local.symlink_metadata()?.file_type();
    if kind.is_dir() {
        builder.append_dir(name, local)?;
        let mut entries: Vec<_> = fs::read_dir(local)?.collect::<io::Result<_>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            pack_entry(
                builder,
                &entry.path(),
                &name.join(entry.file_name()),
                copied,
            )?;
        }
    } else if kind.is_file() || kind.is_symlink() {
        builder.append_path_with_name(local, name)?;
        copied.files += 1;
    } else {
        copied.skipped += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, reply, serve};

    /// An archive as text, so that the fake server can send it.
    fn archive(entries: &[(&str, tar::EntryType, u32, &str)]) -> String {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, kind, mode, content) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            // Written by hand: the crate refuses to pack paths that lead out.
            header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            if kind.is_symlink() {
                header.set_link_name(content).unwrap();
                header.set_size(0);
            } else {
                header.set_size(content.len() as u64);
            }
            header.set_cksum();
            let data = if kind.is_symlink() { "" } else { content };
            builder.append(&header, data.as_bytes()).unwrap();
        }
        String::from_utf8(builder.into_inner().unwrap()).unwrap()
    }

    fn stat(is_dir: bool) -> String {
        let json = format!(r#"{{"name":"x","isDir":{is_dir}}}"#);
        format!(
            "HTTP/1.1 200 OK\r\n{STAT_HEADER}: {}\r\n\r\n",
            STANDARD.encode(json)
        )
    }

    const GONE: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 91\r\n\r\n";

    fn names(folder: &Path) -> Vec<String> {
        fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_folder_is_copied_out_whole_or_not_at_all() {
        let to = tempfile::tempdir().unwrap();
        let files = archive(&[
            ("w/", tar::EntryType::Directory, 0o555, ""),
            ("w/a", tar::EntryType::Regular, 0o644, "hello"),
            ("w/pipe", tar::EntryType::Fifo, 0o644, ""),
        ]);
        let cut_off = "HTTP/1.1 200 OK\r\nContent-Length: 9000\r\n\r\nonly this".to_owned();
        let refused = reply(
            404,
            "Not Found",
            r#"{"message":"no such file or directory"}"#,
        );
        let (client, server) = serve("copyout", vec![cut_off, refused, ok(&files)]);
        for expected in ["before the response", "There is no /srv/w in the container"] {
            let error = client.copy_out("abc", "/srv/w/", to.path()).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(names(to.path()).is_empty(), "nothing is left");
        }
        let copied = client.copy_out("abc", "/srv/w/", to.path()).unwrap();
        assert_eq!((copied.files, copied.skipped), (1, 1));
        assert!(copied.to_string().starts_with("Copied w (1 file) to "));
        assert_eq!(names(to.path()), ["w"], "no temporary folder is left");
        assert_eq!(fs::read(to.path().join("w/a")).unwrap(), b"hello");
        let again = client.copy_out("abc", "/srv/w", to.path()).unwrap_err();
        assert!(again.to_string().contains("already exists"), "{again}");
        let requests = server.join().unwrap();
        assert!(
            requests[0].starts_with("GET /v5.0.0/libpod/containers/abc/archive?path=/srv/w HTTP")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_container_cannot_write_outside_the_folder() {
        let outside = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        let link = outside.path().to_str().unwrap();
        let files = archive(&[
            ("w/", tar::EntryType::Directory, 0o755, ""),
            ("w/../../../up", tar::EntryType::Regular, 0o644, "evil"),
            ("w/link", tar::EntryType::Symlink, 0o777, link),
            ("w/link/evil", tar::EntryType::Regular, 0o644, "evil"),
        ]);
        let (client, server) = serve("copyevil", vec![ok(&files)]);
        client.copy_out("abc", "/w", to.path()).unwrap_err();
        server.join().unwrap();
        assert!(names(outside.path()).is_empty());
        assert!(names(to.path()).is_empty());
    }

    #[test]
    fn paths_in_the_container_are_checked_first() {
        let client = Client::new("/nowhere.sock");
        let here = std::env::temp_dir();
        for path in ["", "etc/hosts", "/", "/w/.."] {
            let error = client.copy_out("abc", path, &here).unwrap_err();
            assert!(matches!(error, Error::Invalid(_)), "{path}: {error}");
        }
    }

    #[test]
    fn files_are_copied_into_a_folder_that_exists() {
        let from = tempfile::tempdir().unwrap();
        let folder = from.path().join("site");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("index.html"), "<p>").unwrap();
        let (client, server) = serve(
            "copyin",
            vec![
                GONE.to_owned(),
                stat(false),
                stat(true),
                stat(true),
                stat(true),
                GONE.to_owned(),
                ok(""),
                stat(true),
                ok(""),
            ],
        );
        for expected in ["There is no folder", "is not a folder", "already exists"] {
            let error = client.copy_in("abc", &folder, "/srv", false).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        let copied = client.copy_in("abc", &folder, "/srv/", false).unwrap();
        assert_eq!(copied.to_string(), "Copied site (1 file) to /srv");
        client.copy_in("abc", &folder, "/srv", true).unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("HEAD /v5.0.0/libpod/containers/abc/archive?path=/srv "));
        assert!(requests[3].contains("archive?path=/srv/site "));
        let sent = &requests[6];
        assert!(
            sent.starts_with("PUT /v5.0.0/libpod/containers/abc/archive?path=/srv "),
            "{sent}"
        );
        assert!(sent.contains("site/index.html") && sent.contains("<p>"));
        assert!(requests[8].starts_with("PUT "), "nothing is asked twice");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_only_where_the_user_points() {
        let from = tempfile::tempdir().unwrap();
        let real = from.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("a"), "a").unwrap();
        std::os::unix::fs::symlink("a", real.join("inner")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(real.join("s")).unwrap();
        std::os::unix::fs::symlink(&real, from.path().join("picked")).unwrap();
        let mut out = tempfile::tempfile().unwrap();
        let copied = pack(&from.path().join("picked"), "picked", &out).unwrap();
        assert_eq!((copied.files, copied.skipped), (2, 1));
        assert!(copied.to_string().contains("; 1 file could not be copied"));
        out.flush().unwrap();
        out.seek(SeekFrom::Start(0)).unwrap();
        let mut archive = tar::Archive::new(out);
        let kinds: Vec<_> = archive
            .entries()
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let path = e.path().unwrap().display().to_string();
                (path, e.header().entry_type())
            })
            .collect();
        let expected = [
            ("picked", tar::EntryType::Directory),
            ("picked/a", tar::EntryType::Regular),
            ("picked/inner", tar::EntryType::Symlink),
        ];
        assert_eq!(kinds, expected.map(|(path, kind)| (path.to_owned(), kind)));
    }
}
