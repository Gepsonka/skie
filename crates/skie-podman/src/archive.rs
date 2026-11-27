//! Exporting images as tar archives (`podman save`).

use std::time::Duration;

use crate::{
    Client,
    client::{qualify_image_ref, url_encode},
    error::Result,
};

impl Client {
    /// Exports an image as an uncompressed `docker-archive` tar, held in memory. Meant for small
    /// images such as extension bundles; the call can take a while for big ones.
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
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        thread,
    };

    use super::*;

    #[test]
    fn save_image_requests_a_docker_archive_and_returns_the_body() {
        let path = std::env::temp_dir().join(format!("skie-save-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nTARX")
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let body = Client::new(&path).save_image("me/ext:1.0").unwrap();
        let request = server.join().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(body, b"TARX");
        assert!(
            request.starts_with(
                "GET /v5.0.0/libpod/images/docker.io/me/ext:1.0/get?format=docker-archive"
            ),
            "{request}"
        );
    }
}
