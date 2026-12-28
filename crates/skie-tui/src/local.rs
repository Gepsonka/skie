//! What the app does itself instead of asking the engine threads: things that need the
//! terminal, the clipboard or a file.

use std::path::PathBuf;

use crate::kube_worker::{KubeObject, KubeQuery};
use crate::settings::Settings;

/// A request the app carries out on the spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Local {
    /// Write something in the user's editor, then use it.
    Edit(EditFor),
    /// Write text to a file.
    SaveText {
        /// Where to.
        path: PathBuf,
        /// What.
        text: String,
    },
    /// Hand the terminal to something in a container.
    Terminal {
        /// What to talk to.
        what: Console,
        /// The container's id.
        id: String,
        /// Its name, for messages.
        name: String,
    },
    /// Hand the terminal to a shell in a Kubernetes pod.
    PodShell {
        /// What to ask `kubectl` for.
        args: Vec<String>,
        /// The pod's name, for messages.
        name: String,
    },
    /// Put text on the clipboard.
    Copy(String),
    /// Read the settings from their file again.
    ReadSettings,
    /// Open a web address in the browser.
    OpenUrl(String),
    /// Keep and use these settings.
    SaveSettings {
        /// The ones shared with the desktop app.
        settings: Box<Settings>,
        /// Whether to look for a newer release at every start.
        check_updates: bool,
    },
}

/// What the terminal is handed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    /// A new shell.
    Shell,
    /// The container's main process.
    Main,
}

/// What happens with a text once the editor is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditFor {
    /// Save it as this quadlet.
    Quadlet {
        /// The quadlet's file name.
        name: String,
    },
    /// Create the pods it describes.
    PlayKube {
        /// Start them too.
        start: bool,
    },
    /// Replace a Kubernetes object with it.
    Object {
        /// The cluster, and the list to show again afterwards.
        refresh: KubeQuery,
        /// The object.
        object: KubeObject,
        /// The text to start with.
        yaml: String,
    },
    /// Apply it to a cluster.
    Apply {
        /// The cluster and namespace, and the list to show again afterwards.
        target: KubeQuery,
        /// Only check it.
        dry_run: bool,
    },
}

/// What a file for Kubernetes starts with.
pub(crate) const MANIFEST: &str = "\
# Write Kubernetes YAML below, save and close the editor.
# Leaving it as it is changes nothing.
apiVersion: v1
kind: Pod
metadata:
  name: example
spec:
  containers:
    - name: web
      image: docker.io/library/nginx:alpine
";
