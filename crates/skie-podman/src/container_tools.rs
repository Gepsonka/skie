//! Things to do with an existing container besides starting and stopping it: rename it, save it as
//! an image, list its processes.

use std::time::Duration;

use serde::Deserialize;

use crate::{
    Client,
    client::url_encode,
    error::{Error, Result},
    transfer::split_image_name,
};

/// Saving copies everything the container has written, which can be a lot.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(1800);
/// Names that every Podman version knows and that need no `ps` in the container.
const COLUMNS: &str = "user,pid,ppid,pcpu,etime,time,args";

/// The processes of a container, as a table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Processes {
    pub titles: Vec<String>,
    /// One row per process, with a value for each title.
    pub processes: Vec<Vec<String>>,
}

impl Processes {
    /// Cuts the times to whole units: nobody can read `1h2m3.456789s`.
    fn round_times(mut self) -> Self {
        for (column, title) in self.titles.iter().enumerate() {
            if matches!(title.as_str(), "ELAPSED" | "TIME") {
                for cell in self
                    .processes
                    .iter_mut()
                    .filter_map(|row| row.get_mut(column))
                {
                    *cell = whole_units(cell);
                }
            }
        }
        self
    }
}

fn whole_units(elapsed: &str) -> String {
    let Some((whole, fraction)) = elapsed.split_once('.') else {
        return elapsed.to_owned();
    };
    let unit = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    format!("{whole}{unit}")
}

impl Client {
    /// Renames a container (`podman rename`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status, e.g. because the name is taken or has characters that are not allowed.
    pub fn rename_container(&self, id: &str, name: &str) -> Result<()> {
        self.send(
            "POST",
            &format!(
                "/libpod/containers/{}/rename?name={}",
                url_encode(id),
                url_encode(name)
            ),
            None,
        )
        .map(|_| ())
    }

    /// Saves a container's files and settings as the image `name` (`podman commit`). Volumes are
    /// not included. A running container is paused meanwhile, so that its files fit together.
    ///
    /// # Errors
    ///
    /// Returns an error if `name` is not a valid image name, the Podman socket cannot be reached,
    /// or Podman answers with a non-2xx status.
    pub fn commit_container(&self, id: &str, name: &str) -> Result<()> {
        let (repo, tag) = split_image_name(name).map_err(Error::Invalid)?;
        self.send_with_timeout(
            "POST",
            &format!(
                "/libpod/commit?container={}&repo={}&tag={}&pause=true",
                url_encode(id),
                url_encode(&repo),
                url_encode(&tag)
            ),
            None,
            COMMIT_TIMEOUT,
        )
        .map(|_| ())
    }

    /// The processes in a running container (`podman top`).
    ///
    /// # Errors
    ///
    /// Returns an error if the container is not running, the Podman socket cannot be reached,
    /// Podman answers with a non-2xx status, or the response is not the expected JSON.
    pub fn processes(&self, id: &str) -> Result<Processes> {
        self.get_json(&format!(
            "/libpod/containers/{}/top?stream=false&ps_args={COLUMNS}",
            url_encode(id)
        ))
        .map(Processes::round_times)
    }
}

#[cfg(test)]
mod tests {
    use super::whole_units;
    use crate::testutil::{ok, serve};

    #[test]
    fn elapsed_times_are_cut_to_whole_units() {
        for (from, to) in [
            ("460.795618ms", "460ms"),
            ("1h2m3.4567s", "1h2m3s"),
            ("0s", "0s"),
        ] {
            assert_eq!(whole_units(from), to);
        }
    }

    #[test]
    fn containers_are_renamed_committed_and_listed() {
        let top = r#"{"Titles":["USER","ELAPSED"],"Processes":[["root","1.5s"]]}"#;
        let (client, server) = serve(
            "container-tools",
            vec![ok(""), ok(r#"{"Id":"x"}"#), ok(top)],
        );
        client.rename_container("abc", "a b").unwrap();
        client
            .commit_container("abc", "localhost:5000/me/app")
            .unwrap();
        let processes = client.processes("abc").unwrap();
        assert_eq!(processes.titles, ["USER", "ELAPSED"]);
        assert_eq!(processes.processes, [["root", "1s"]]);
        assert!(client.commit_container("abc", "Bad:1").is_err());

        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /v5.0.0/libpod/containers/abc/rename?name=a%20b "));
        assert!(requests[1].starts_with(
            "POST /v5.0.0/libpod/commit?container=abc&repo=localhost:5000/me/app&tag=latest&pause=true "
        ));
        assert!(requests[2].starts_with("GET /v5.0.0/libpod/containers/abc/top?"));
    }
}
