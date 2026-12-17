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
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        thread,
    };

    use super::*;

    #[test]
    fn save_image_requests_a_docker_archive_and_returns_the_body() {
        let path = crate::transport::test_endpoint("save");
        let _ = std::fs::remove_file(&path);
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
