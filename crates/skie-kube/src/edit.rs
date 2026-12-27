//! Changing an object that is in the cluster, by editing its YAML.

use serde_yaml_ng::Value as Yaml;

use crate::{
    Error, Result,
    kubectl::{Kubectl, REQUEST_TIMEOUT, Runner, Target},
    resources::ResourceKind,
};

/// The YAML of an object as `kubectl get` prints it, without its `status`. Only the cluster
/// writes that, so it would be in the way when editing.
#[must_use]
pub fn editable(yaml: &str) -> String {
    let mut in_status = false;
    yaml.lines()
        .filter(|line| {
            // A list may start in the first column too.
            if !line.is_empty() && !line.starts_with([' ', '-', '#']) {
                in_status = *line == "status:" || line.starts_with("status: ");
            }
            !in_status
        })
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// Fails unless `yaml` is still the object that was opened: another name would replace, or fail
/// to find, something else.
fn check_same(target: &Target, kind: ResourceKind, name: &str, yaml: &str) -> Result<()> {
    let object: Yaml = serde_yaml_ng::from_str(yaml)
        .map_err(|e| Error::Invalid(format!("this is not the YAML of one object: {e}")))?;
    let text = |value: Option<&Yaml>| value.and_then(Yaml::as_str).map(str::to_owned);
    let metadata = object.get("metadata");
    let same_kind = text(object.get("kind")).is_some_and(|found| {
        let expected = kind.kubectl().split('.').next().unwrap_or_default();
        found.eq_ignore_ascii_case(expected)
    });
    let same_name = text(metadata.and_then(|m| m.get("name"))).as_deref() == Some(name);
    let same_namespace = !kind.namespaced()
        || text(metadata.and_then(|m| m.get("namespace")))
            .is_none_or(|found| Some(found.as_str()) == target.namespace());
    if same_kind && same_name && same_namespace {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "the kind, name and namespace of “{name}” cannot be changed; apply the YAML to create \
             another object"
        )))
    }
}

impl<R: Runner> Kubectl<R> {
    /// Replaces an object with its edited `yaml` (`kubectl replace -f -`). The `resourceVersion`
    /// in it makes the cluster refuse if the object was changed since it was read.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `yaml` is not the object `name` any more, or if that was changed
    /// meanwhile; otherwise fails if kubectl fails (not found, cannot start, or the cluster does
    /// not accept the change).
    pub fn replace(
        &self,
        target: &Target,
        kind: ResourceKind,
        name: &str,
        yaml: &str,
    ) -> Result<String> {
        let mut args = Self::scoped(target, kind, name)?;
        check_same(target, kind, name, yaml)?;
        args.extend(["replace", "-f", "-", REQUEST_TIMEOUT].map(str::to_owned));
        self.runner().run(&args, Some(yaml)).map_err(|error| {
            if error.to_string().contains("the object has been modified") {
                Error::Invalid(format!(
                    "{name} was changed in the cluster since you opened it, so nothing was saved. \
                     Open it again to edit the latest version."
                ))
            } else {
                error
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const POD: &str = "\
apiVersion: v1
kind: Pod
metadata:
  name: web
  namespace: apps
  resourceVersion: \"7\"
spec:
  containers:
  - name: status
status:
  conditions:
  - type: Ready
";

    #[test]
    fn the_status_is_left_out_and_nothing_else() {
        let expected = POD.split("status:\n").next().unwrap();
        assert_eq!(editable(POD), expected);
        let list = "status:\n- a\nkind: Pod\n# end\n";
        assert_eq!(editable(list), "kind: Pod\n# end\n");
        assert_eq!(editable("status: {}\nkind: Pod"), "kind: Pod\n");
        assert_eq!(editable("statuses: 1\n"), "statuses: 1\n");
    }

    struct Fake {
        calls: Mutex<Vec<(String, Option<String>)>>,
        fails: Option<&'static str>,
    }

    impl Runner for &Fake {
        fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String> {
            let call = (args.join(" "), stdin.map(str::to_owned));
            self.calls.lock().unwrap().push(call);
            self.fails.map_or_else(
                || Ok("pod/web replaced\n".to_owned()),
                |why| Err(Error::Invalid(why.to_owned())),
            )
        }
    }

    fn save(fake: &Fake, yaml: &str) -> Result<String> {
        let target = Target::new("dev", Some("apps".to_owned())).unwrap();
        Kubectl::with_runner(fake).replace(&target, ResourceKind::Pod, "web", yaml)
    }

    #[test]
    fn an_edited_object_is_replaced_in_its_own_place() {
        let fake = Fake {
            calls: Mutex::default(),
            fails: None,
        };
        save(&fake, POD).unwrap();
        let (args, stdin) = fake.calls.lock().unwrap().remove(0);
        assert!(
            args.starts_with("--context=dev --namespace=apps replace -f - "),
            "{args}"
        );
        assert_eq!(stdin.as_deref(), Some(POD));
        for (from, to) in [
            ("name: web", "name: other"),
            ("namespace: apps", "namespace: prod"),
            ("kind: Pod", "kind: Service"),
            ("kind: Pod", "kind: Pod\n---\nkind: Pod"),
            ("kind: Pod", "kind: [Pod"),
        ] {
            assert!(save(&fake, &POD.replace(from, to)).is_err(), "{to}");
        }
        assert!(fake.calls.lock().unwrap().is_empty(), "nothing was sent");
    }

    #[test]
    fn a_change_by_someone_else_is_not_overwritten() {
        let refused = |why| {
            let fake = Fake {
                calls: Mutex::default(),
                fails: Some(why),
            };
            save(&fake, POD).unwrap_err().to_string()
        };
        let conflict = "Operation cannot be fulfilled on pods \"web\": the object has been modified; please apply your changes to the latest version and try again";
        assert!(refused(conflict).contains("Open it again"));
        assert_eq!(refused("spec: Forbidden"), "spec: Forbidden");
    }
}
