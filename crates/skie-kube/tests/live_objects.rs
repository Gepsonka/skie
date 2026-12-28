//! The small kinds against a real cluster. Ignored by default; it creates and deletes the
//! namespace `skie-test` in the context that `SKIE_TEST_CONTEXT` names:
//! `SKIE_TEST_CONTEXT=skie cargo test -p skie-kube --test live_objects -- --ignored`

use std::{
    thread,
    time::{Duration, Instant},
};

use skie_kube::{Kubectl, ResourceKind, Target, objects::Object, resources::Health};

const NAMESPACE: &str = "skie-test";
const MANIFEST: &str = r#"
apiVersion: v1
kind: ConfigMap
metadata: {name: settings}
data: {app.ini: "debug=1"}
---
apiVersion: v1
kind: Secret
metadata: {name: db}
stringData: {password: hunter2}
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: data}
spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Mi}}}
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: shop}
spec:
  ingressClassName: none
  rules:
  - host: shop.test
    http: {paths: [{path: /api, pathType: Prefix, backend: {service: {name: api, port: {number: 80}}}}]}
---
apiVersion: batch/v1
kind: CronJob
metadata: {name: nightly}
spec:
  schedule: "0 3 * * *"
  suspend: true
  jobTemplate: {spec: {template: {spec: {restartPolicy: Never, containers: [{name: c, image: "rancher/mirrored-library-busybox:1.36.1"}]}}}}
---
apiVersion: batch/v1
kind: Job
metadata: {name: hello}
spec:
  template:
    spec:
      restartPolicy: Never
      containers: [{name: c, image: "rancher/mirrored-library-busybox:1.36.1", command: [echo, hello from the job]}]
"#;

#[test]
#[ignore = "needs a cluster, named by SKIE_TEST_CONTEXT"]
fn small_kinds_are_listed_inspected_and_deleted() {
    let context = std::env::var("SKIE_TEST_CONTEXT").expect("SKIE_TEST_CONTEXT names a context");
    let kubectl = Kubectl::new();
    let target = Target::new(context.clone(), Some(NAMESPACE.to_owned())).unwrap();
    let _ = kubectl.delete_namespace(&context, NAMESPACE);
    kubectl.create_namespace(&context, NAMESPACE).unwrap();
    kubectl.apply(&target, MANIFEST, false).unwrap();

    let find = |kind: ResourceKind, name: &str| -> Object {
        let found = kubectl.objects(&target, kind).unwrap();
        found.into_iter().find(|o| o.name == name).unwrap()
    };
    let facts =
        |object: &Object| -> Vec<String> { object.facts.iter().map(|fact| fact.text(0)).collect() };
    assert_eq!(
        facts(&find(ResourceKind::ConfigMap, "settings")),
        ["app.ini"]
    );
    assert_eq!(
        facts(&find(ResourceKind::Secret, "db")),
        ["Opaque", "password"]
    );
    assert_eq!(
        facts(&find(ResourceKind::Ingress, "shop")),
        ["none", "shop.test/api", ""]
    );
    let nightly = find(ResourceKind::CronJob, "nightly");
    assert_eq!(facts(&nightly), ["0 3 * * *", "never"]);
    assert_eq!(nightly.status, Some(("Suspended".into(), Health::Unknown)));
    let data = find(ResourceKind::VolumeClaim, "data");
    assert_eq!(facts(&data)[..2], ["1Mi", "RWO"]);

    // "hunter2" in base64, which `kubectl apply` also keeps in an annotation.
    let shown = kubectl.yaml(&target, ResourceKind::Secret, "db").unwrap();
    assert!(
        !shown.contains("aHVudGVyMg") && !shown.contains("hunter2"),
        "{shown}"
    );
    let full = kubectl.full_yaml(&target, ResourceKind::Secret, "db");
    assert!(full.unwrap().contains("aHVudGVyMg=="));
    let described = kubectl
        .describe(&target, ResourceKind::Secret, "db")
        .unwrap();
    assert!(
        !described.contains("aHVudGVyMg") && !described.contains("hunter2"),
        "{described}"
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let job = find(ResourceKind::Job, "hello");
        if job.status == Some(("Complete".into(), Health::Ok)) {
            assert_eq!(facts(&job), ["1/1"]);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the job is still {:?}",
            job.status
        );
        thread::sleep(Duration::from_secs(1));
    }
    let logs = kubectl
        .logs(
            &target,
            ResourceKind::Job,
            "hello",
            10,
            &skie_kube::LogSource::default(),
        )
        .unwrap();
    assert!(logs.contains("hello from the job"), "{logs}");

    for (kind, name) in [
        (ResourceKind::Job, "hello"),
        (ResourceKind::CronJob, "nightly"),
        (ResourceKind::Ingress, "shop"),
        (ResourceKind::ConfigMap, "settings"),
        (ResourceKind::Secret, "db"),
        (ResourceKind::VolumeClaim, "data"),
    ] {
        kubectl.describe(&target, kind, name).unwrap();
        kubectl.yaml(&target, kind, name).unwrap();
        kubectl.delete(&target, kind, name).unwrap();
        let left = kubectl.objects(&target, kind).unwrap();
        assert!(
            !left.iter().any(|o| o.name == name),
            "{name} is still there"
        );
    }
    kubectl.delete_namespace(&context, NAMESPACE).unwrap();
}
