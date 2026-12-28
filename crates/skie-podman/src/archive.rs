//! Moving images, containers and volumes in and out as tar archives: `podman save`, `load`,
//! `export` and `import`, `podman volume export` and `import`. Everything but [`Client::save_image`] streams, so size does not matter.

use std::{
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

use crate::{
    Client,
    body_stream::{Payload, StreamRequest, stream, try_stream},
    client::{API_PREFIX, qualify_image_ref, url_encode},
    error::{Error, Result},
    models::nullable,
};

/// Podman packs or unpacks the whole archive before it answers, which takes minutes for big ones.
const IDLE_TIMEOUT: Duration = Duration::from_secs(1800);

impl Client {
    /// Exports an image as an uncompressed `docker-archive` tar, held in memory. Meant for small
    /// images such as extension bundles; the call can take a while for big ones.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status. The 300 s timeout also applies.
    pub fn save_image(&self, reference: &str) -> Result<Vec<u8>> {
        let reference = qualify_image_ref(reference);
        let resp = self.send_with_timeout(
            "GET",
            &format!(
                "/libpod/images/{}/get?format=docker-archive&compress=false",
                url_encode(&reference)
            ),
            None,
            Duration::from_secs(300),
        )?;
        Ok(resp.body)
    }

    /// Saves images to one `docker-archive` file that `podman load` and `docker load` read
    /// (`podman save`). References are names or ids as Podman lists them; only names are kept in
    /// the archive. Returns the size of the file.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, the connection breaks, or the file cannot be written. `dest` is then left as it was.
    pub fn save_images_to(&self, references: &[String], dest: &Path) -> Result<u64> {
        let mut target =
            format!("{API_PREFIX}/libpod/images/export?format=docker-archive&compress=false");
        for reference in references {
            target.push_str("&references=");
            target.push_str(&url_encode(reference));
        }
        self.download(&target, dest)
    }

    /// Writes a container's filesystem to a tar file (`podman export`). Volumes are not included.
    /// Returns the size of the file.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, the connection breaks, or the file cannot be written. `dest` is then left as it was.
    pub fn export_container_to(&self, id: &str, dest: &Path) -> Result<u64> {
        self.download(
            &format!("{API_PREFIX}/libpod/containers/{}/export", url_encode(id)),
            dest,
        )
    }

    /// Loads the images in an archive made by `podman save` or `docker save` (`podman load`) and
    /// returns their names.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, the Podman socket cannot be reached, Podman
    /// answers with a non-2xx status (e.g. not an image archive), or the response is not the
    /// expected JSON.
    pub fn load_images_from(&self, archive: &Path) -> Result<Vec<String>> {
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "PascalCase", default)]
        struct Loaded {
            #[serde(deserialize_with = "nullable")]
            names: Vec<String>,
        }
        let body = self.upload(&format!("{API_PREFIX}/libpod/images/load"), archive)?;
        Ok(serde_json::from_slice::<Loaded>(&body)?.names)
    }

    /// Creates an image named `reference` from a tar of a filesystem, such as one written by
    /// [`Client::export_container_to`] (`podman import`). The image has no command or other
    /// settings. Returns its id.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, the Podman socket cannot be reached, Podman
    /// answers with a non-2xx status, or the response is not the expected JSON.
    pub fn import_image_from(&self, archive: &Path, reference: &str) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Imported {
            id: String,
        }
        let target = format!(
            "{API_PREFIX}/libpod/images/import?reference={}",
            url_encode(reference)
        );
        let body = self.upload(&target, archive)?;
        Ok(serde_json::from_slice::<Imported>(&body)?.id)
    }

    /// Writes a volume's files to a tar file (`podman volume export`). Returns the size of the file.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman is older than 5.6 or answers
    /// with a non-2xx status, the connection breaks, or the file cannot be written. `dest` is then
    /// left as it was.
    pub fn export_volume_to(&self, name: &str, dest: &Path) -> Result<u64> {
        self.download(
            &format!("{API_PREFIX}/libpod/volumes/{}/export", url_encode(name)),
            dest,
        )
        .map_err(explain_missing_endpoint)
    }

    /// Unpacks a tar file into a volume that exists (`podman volume import`). Files in the volume
    /// with the same names are replaced; others stay.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, the Podman socket cannot be reached, or Podman
    /// is older than 5.6 or answers with a non-2xx status (e.g. not a tar file).
    pub fn import_volume_from(&self, name: &str, archive: &Path) -> Result<()> {
        self.upload(
            &format!("{API_PREFIX}/libpod/volumes/{}/import", url_encode(name)),
            archive,
        )
        .map(|_| ())
        .map_err(explain_missing_endpoint)
    }

    /// Streams a response into `dest`. The data goes to a temporary file next to it first, so
    /// that a failure neither leaves half an archive nor damages a file that was there before.
    pub(crate) fn download(&self, target: &str, dest: &Path) -> Result<u64> {
        let part = part_path(dest)?;
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(&part)
            .map_err(|e| file_error("write", &part, &e))?;
        let mut size = 0;
        let result = try_stream(
            self.socket(),
            StreamRequest {
                method: "GET",
                target,
                headers: &[],
                payload: Payload::Empty,
                idle_timeout: IDLE_TIMEOUT,
            },
            &mut |chunk| {
                size += chunk.len() as u64;
                file.write_all(chunk)
                    .map_err(|e| file_error("write", dest, &e))
            },
        );
        // Windows cannot rename or delete a file that is still open.
        drop(file);
        let result = result
            .and_then(|()| fs::rename(&part, dest).map_err(|e| file_error("write", dest, &e)));
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result.map(|()| size)
    }

    /// Posts a tar file and returns the whole (small) response.
    fn upload(&self, target: &str, archive: &Path) -> Result<Vec<u8>> {
        let read_error = |e| file_error("read", archive, &e);
        let file = File::open(archive).map_err(read_error)?;
        let len = file.metadata().map_err(read_error)?.len();
        self.send_tar("POST", target, file, len)
    }

    /// Sends `len` bytes of a tar file and returns the whole (small) response.
    pub(crate) fn send_tar(
        &self,
        method: &str,
        target: &str,
        file: File,
        len: u64,
    ) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        stream(
            self.socket(),
            StreamRequest {
                method,
                target,
                headers: &[],
                payload: Payload::Tar(file, len),
                idle_timeout: IDLE_TIMEOUT,
            },
            &mut |chunk| body.extend_from_slice(chunk),
        )?;
        Ok(body)
    }
}

/// Podman before 5.6 has no way to export or import volumes, and only says `Not Found`.
fn explain_missing_endpoint(error: Error) -> Error {
    match error {
        Error::Api {
            status: 404,
            message,
        } if !message.contains("no such volume") => Error::Invalid(
            "This engine cannot export or import volumes; that needs Podman 5.6 or later".into(),
        ),
        other => other,
    }
}

/// A hidden name in the same folder as `dest`, so that the final rename stays on one disk.
fn part_path(dest: &Path) -> Result<PathBuf> {
    let name = dest
        .file_name()
        .ok_or_else(|| Error::Invalid(format!("{} is not a file name", dest.display())))?;
    Ok(dest.with_file_name(format!(
        ".{}.{}.part",
        name.to_string_lossy(),
        std::process::id()
    )))
}

/// [`Error::Io`] speaks of the connection to Podman; this names the file instead.
fn file_error(verb: &str, path: &Path, e: &std::io::Error) -> Error {
    Error::Invalid(format!("Couldn't {verb} {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::{io::Read as _, thread};

    use super::*;
    use crate::testutil::{ok, reply, serve};

    #[test]
    fn save_image_requests_a_docker_archive_and_returns_the_body() {
        let path = crate::transport::test_endpoint("save");
        let _ = fs::remove_file(&path);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nTARX")
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let body = Client::new(&path).save_image("me/ext:1.0").unwrap();
        let request = server.join().unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(body, b"TARX");
        assert!(
            request.starts_with(
                "GET /v5.0.0/libpod/images/docker.io/me/ext:1.0/get?format=docker-archive"
            ),
            "{request}"
        );
    }

    /// A fresh folder for the files of one test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-archive-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn several_images_are_saved_to_one_file() {
        let dir = folder("save");
        let dest = dir.join("images.tar");
        let (client, server) = serve("savemany", vec![ok("TAR DATA")]);
        let names = [
            "docker.io/library/nginx:1".to_owned(),
            "localhost:5000/a:2".to_owned(),
        ];
        assert_eq!(client.save_images_to(&names, &dest).unwrap(), 8);
        assert!(server.join().unwrap()[0].starts_with(
            "GET /v5.0.0/libpod/images/export?format=docker-archive&compress=false\
             &references=docker.io/library/nginx:1&references=localhost:5000/a:2 HTTP"
        ));
        assert_eq!(fs::read(&dest).unwrap(), b"TAR DATA");
        assert_eq!(files(&dir), ["images.tar"], "no temporary file is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_export_keeps_the_file_that_was_there() {
        let dir = folder("export");
        let dest = dir.join("web.tar");
        fs::write(&dest, "precious").unwrap();
        let cut_off = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nonly this".to_owned();
        let cut_off_chunked =
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nonly\r\n".to_owned();
        let refused = reply(404, "Not Found", r#"{"message":"no such container"}"#);
        let (client, server) = serve("exportfail", vec![cut_off, cut_off_chunked, refused]);
        for expected in [
            "before the response",
            "before the response",
            "no such container",
        ] {
            let error = client.export_container_to("abc", &dest).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(server.join().unwrap()[0].starts_with("GET /v5.0.0/libpod/containers/abc/export "));
        assert_eq!(fs::read(&dest).unwrap(), b"precious");
        assert_eq!(files(&dir), ["web.tar"], "no temporary file is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loading_sends_the_file_and_returns_the_names() {
        let dir = folder("load");
        let archive = dir.join("a.tar");
        fs::write(&archive, "TAR").unwrap();
        let (client, server) = serve(
            "load",
            vec![
                ok(r#"{"Names":["localhost/a:1"]}"#),
                ok(r#"{"Names":null}"#),
            ],
        );
        assert_eq!(
            client.load_images_from(&archive).unwrap(),
            ["localhost/a:1"]
        );
        assert!(client.load_images_from(&archive).unwrap().is_empty());
        let request = &server.join().unwrap()[0];
        assert!(
            request.starts_with("POST /v5.0.0/libpod/images/load "),
            "{request}"
        );
        assert!(
            request.contains("Content-Type: application/x-tar\r\n"),
            "{request}"
        );
        assert!(request.ends_with("\r\n\r\nTAR"), "{request}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn importing_names_the_image() {
        let dir = folder("import");
        let archive = dir.join("fs.tar");
        fs::write(&archive, "TAR").unwrap();
        let (client, server) = serve("import", vec![ok(r#"{"Id":"sha256:12"}"#)]);
        let id = client
            .import_image_from(&archive, "localhost/fs:1")
            .unwrap();
        assert_eq!(id, "sha256:12");
        let request = &server.join().unwrap()[0];
        assert!(
            request.starts_with("POST /v5.0.0/libpod/images/import?reference=localhost/fs:1 "),
            "{request}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn volumes_are_exported_and_imported() {
        let dir = folder("volume");
        let archive = dir.join("data.tar");
        let missing = r#"{"cause":"no such volume","message":"no such volume"}"#;
        let (client, server) = serve(
            "volume",
            vec![
                ok("TAR"),
                reply(204, "No Content", ""),
                reply(404, "Not Found", missing),
                reply(404, "Not Found", r#"{"message":"Not Found"}"#),
            ],
        );
        assert_eq!(client.export_volume_to("my data", &archive).unwrap(), 3);
        client.import_volume_from("other", &archive).unwrap();
        for expected in ["no such volume", "needs Podman 5.6"] {
            let error = client.import_volume_from("gone", &archive).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /v5.0.0/libpod/volumes/my%20data/export "));
        assert!(requests[1].starts_with("POST /v5.0.0/libpod/volumes/other/import "));
        assert!(requests[1].ends_with("\r\n\r\nTAR"), "{}", requests[1]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_named_in_the_error() {
        let error = Client::new("/nowhere.sock")
            .load_images_from(Path::new("/no/such.tar"))
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("Couldn't read /no/such.tar"), "{error}");
    }
}
