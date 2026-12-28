//! What the image checkers of extensions find.

use serde_json::Value;
use skie_podman::models::Image;

/// How bad what a checker found is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// One thing a checker looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCheck {
    pub name: String,
    /// Whether the image is fine in this respect.
    pub passed: bool,
    /// Only of what is not fine, and only if the checker says.
    pub severity: Option<Severity>,
    /// Markdown; often empty.
    pub description: String,
}

/// What one checker has to say about an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReport {
    /// The checker's name.
    pub checker: String,
    /// The worst first and what is fine last, or why the checker could not tell.
    pub result: Result<Vec<ImageCheck>, String>,
}

/// An image as Podman Desktop describes it to a checker.
pub fn image_info(image: &Image) -> Value {
    let mut info = serde_json::to_value(image).unwrap_or(Value::Null);
    if let Value::Object(fields) = &mut info {
        for (key, value) in [
            ("engineId", Value::from("podman")),
            ("engineName", Value::from("Podman")),
            ("engineType", Value::from("podman")),
            ("isManifest", Value::from(image.is_manifest_list)),
        ] {
            fields.insert(key.to_owned(), value);
        }
    }
    info
}

/// Reads what a checker returned: `{ checks: [{ name, status, severity, markdownDescription }] }`,
/// or nothing at all.
pub fn parse(found: &Value) -> Result<Vec<ImageCheck>, String> {
    if found.is_null() {
        return Ok(Vec::new());
    }
    let Some(checks) = found.get("checks").and_then(Value::as_array) else {
        return Err("the image checker returned no list of checks".to_owned());
    };
    let mut checks: Vec<ImageCheck> = checks.iter().map(read).collect::<Result<_, _>>()?;
    checks.sort_by_key(|check| (check.passed, std::cmp::Reverse(check.severity)));
    Ok(checks)
}

fn read(check: &Value) -> Result<ImageCheck, String> {
    let text = |key: &str| check.get(key).and_then(Value::as_str);
    let name = text("name").ok_or("the image checker returned a check without a name")?;
    let passed = match text("status") {
        Some("success") => true,
        Some("failed") => false,
        _ => return Err(format!("the image checker did not say how “{name}” went")),
    };
    Ok(ImageCheck {
        // One line, whatever is in it.
        name: name.split_whitespace().collect::<Vec<_>>().join(" "),
        passed,
        severity: text("severity")
            .and_then(Severity::parse)
            .filter(|_| !passed),
        description: text("markdownDescription")
            .unwrap_or_default()
            .trim()
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_worst_comes_first() {
        let found = json!({ "checks": [
            { "name": "fine", "status": "success", "severity": "high" },
            { "name": "small", "status": "failed", "severity": "low" },
            { "name": "unrated", "status": "failed", "severity": "awful" },
            { "name": "bad", "status": "failed", "severity": "critical", "markdownDescription": " Fix *it*\n" },
            { "name": "also\n small", "status": "failed", "severity": "low" },
        ]});
        let checks = parse(&found).unwrap();
        let order: Vec<_> = checks
            .iter()
            .map(|check| (check.name.as_str(), check.severity.map(Severity::label)))
            .collect();
        assert_eq!(
            order,
            [
                ("bad", Some("critical")),
                ("small", Some("low")),
                ("also small", Some("low")),
                ("unrated", None),
                ("fine", None),
            ]
        );
        assert_eq!(checks[0].description, "Fix *it*");
    }

    #[test]
    fn an_answer_that_makes_no_sense_is_an_error() {
        assert_eq!(parse(&Value::Null), Ok(Vec::new()), "nothing to say");
        assert_eq!(parse(&json!({ "checks": [] })), Ok(Vec::new()));
        for wrong in [
            json!([]),
            json!({ "checks": 1 }),
            json!({ "checks": [{ "status": "failed" }] }),
            // Neither good nor bad must not pass for good.
            json!({ "checks": [{ "name": "x", "status": "maybe" }] }),
        ] {
            assert!(parse(&wrong).is_err(), "{wrong}");
        }
    }
}
