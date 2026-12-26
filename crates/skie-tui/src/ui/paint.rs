//! Colours for the parts of a line: labels, bars, and JSON and YAML.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::theme;

/// Where the values start on the text pages and in the summaries.
const LABEL: usize = 16;

/// A labelled value: the label quiet, a bar in the accent. Any other line is ordinary text.
pub(super) fn labelled(text: &str) -> Line<'_> {
    let at = text.char_indices().nth(LABEL).map(|(at, _)| at);
    match at.and_then(|at| text.split_at_checked(at)) {
        // Labels are filled up with spaces, which sentences are not.
        Some((label, value)) if label.ends_with("  ") => {
            let mut spans = vec![Span::styled(label, theme::quiet())];
            if matches!(label.trim_end(), "State" | "Status" | "Health") {
                spans.push(Span::styled(value, Style::new().fg(state(value))));
            } else {
                spans.extend(bar(value));
            }
            Line::from(spans)
        }
        _ => Line::from(text),
    }
}

/// The colour of a state, by its first word.
fn state(value: &str) -> Color {
    let word = value
        .split(|sign: char| !sign.is_alphanumeric())
        .next()
        .unwrap_or_default();
    match word.to_lowercase().as_str() {
        "running" | "healthy" | "active" | "ready" => theme::green(),
        "paused" | "starting" | "degraded" | "restarting" | "stopping" => theme::amber(),
        "unhealthy" | "failed" | "dead" | "error" => theme::red(),
        "exited" | "created" | "stopped" | "configured" | "inactive" => theme::gray(),
        _ => theme::text(),
    }
}

/// Text with a bar in it: the full part in the accent, the rest faint.
fn bar(text: &str) -> Vec<Span<'_>> {
    let color = |sign: char| match sign {
        '▁'..='█' => Some(theme::accent_text()),
        '░' => Some(theme::border_strong()),
        _ => None,
    };
    runs(text, color)
        .map(|(part, color)| {
            Span::styled(
                part,
                color.map_or_else(Style::new, |color| Style::new().fg(color)),
            )
        })
        .collect()
}

/// The parts of `text` whose characters are of the same kind.
fn runs<K: PartialEq>(text: &str, kind: impl Fn(char) -> K) -> impl Iterator<Item = (&str, K)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = kind(rest.chars().next()?);
        let end = rest.find(|sign| kind(sign) != first).unwrap_or(rest.len());
        let (part, after) = rest.split_at_checked(end)?;
        rest = after;
        Some((part, first))
    })
}

/// A line of JSON or YAML: keys, texts, numbers and words such as `true` each in their colour.
pub(super) fn data(text: &str) -> Line<'_> {
    let indent = text.len().saturating_sub(text.trim_start().len());
    let (space, mut rest) = text.split_at_checked(indent).unwrap_or(("", text));
    let mut spans = vec![Span::raw(space)];
    if rest.starts_with('#') {
        spans.push(Span::styled(rest, theme::quiet()));
        return Line::from(spans);
    }
    while let Some(after) = rest.strip_prefix("- ") {
        spans.push(Span::styled("- ", theme::quiet()));
        rest = after;
    }
    if let Some((key, after)) = key(rest) {
        spans.push(Span::styled(key, Style::new().fg(theme::info())));
        spans.push(Span::styled(":", theme::quiet()));
        rest = after;
    }
    let body = rest.trim_start();
    spans.push(Span::raw(
        rest.get(..rest.len().saturating_sub(body.len()))
            .unwrap_or_default(),
    ));
    let value = body.strip_suffix(',').unwrap_or(body);
    spans.push(Span::styled(value, value_style(value)));
    if value.len() < body.len() {
        spans.push(Span::styled(",", theme::quiet()));
    }
    Line::from(spans)
}

/// The key a line starts with, and what follows its colon.
fn key(text: &str) -> Option<(&str, &str)> {
    let end = if let Some(quoted) = text.strip_prefix('"') {
        // The closing quote; an escaped one belongs to the key.
        let mut escaped = false;
        let close = quoted.find(|sign| {
            let closes = sign == '"' && !escaped;
            escaped = sign == '\\' && !escaped;
            closes
        })?;
        close.saturating_add(2)
    } else {
        text.find(": ")
            .or_else(|| text.strip_suffix(':').map(str::len))?
    };
    let (key, after) = text.split_at_checked(end)?;
    Some((key, after.strip_prefix(':')?))
}

fn value_style(value: &str) -> Style {
    match value {
        "" | "{" | "}" | "[" | "]" | "{}" | "[]" | "|" | "|-" | "---" => theme::quiet(),
        "true" | "false" | "null" => Style::new().fg(theme::amber()),
        number if number.parse::<f64>().is_ok() => Style::new().fg(theme::peach()),
        _ => Style::new().fg(theme::green()),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use ratatui::text::Line;

    use super::{data, labelled};
    use crate::theme;

    /// The coloured parts, and that nothing of the text is lost.
    fn parts(line: &Line<'_>, text: &str) -> Vec<(String, Option<Color>)> {
        let all: String = line.spans.iter().map(|span| &*span.content).collect();
        assert_eq!(all, text);
        line.spans
            .iter()
            .filter(|span| !span.content.trim().is_empty())
            .map(|span| (span.content.to_string(), span.style.fg))
            .collect()
    }

    fn color(text: &str, part: &str) -> Option<Color> {
        parts(&data(text), text)
            .into_iter()
            .find(|(found, _)| found == part)
            .unwrap_or_else(|| panic!("no part {part} in {text}"))
            .1
    }

    #[test]
    fn json_and_yaml_have_their_keys_and_values_coloured() {
        let info = Some(theme::info());
        assert_eq!(color(r#"  "Pid": 12,"#, r#""Pid""#), info);
        assert_eq!(color(r#"  "Pid": 12,"#, "12"), Some(theme::peach()));
        assert_eq!(color(r#"  "a\": b": true"#, r#""a\": b""#), info);
        assert_eq!(color(r#"  "a: b","#, r#""a: b""#), Some(theme::green()));
        assert_eq!(color("  - name: web", "name"), info);
        assert_eq!(color("  - name: web", "web"), Some(theme::green()));
        assert_eq!(color("spec:", "spec"), info);
        assert_eq!(color("image: a:1", "a:1"), Some(theme::green()));
        assert_eq!(color("on: true", "true"), Some(theme::amber()));
        for text in ["", "{", "# a: b", "-", "\"", "é: ü", "\"a\" b"] {
            parts(&data(text), text);
        }
    }

    #[test]
    fn labels_are_quiet_and_bars_stand_out() {
        let text = "CPU             ██░░ 50%";
        let found = parts(&labelled(text), text);
        assert_eq!(found.len(), 4, "{found:?}");
        assert_eq!(
            found.get(1).and_then(|part| part.1),
            Some(theme::accent_text())
        );
        let text = "State           running (healthy)";
        let found = parts(&labelled(text), text);
        assert_eq!(found.get(1).and_then(|part| part.1), Some(theme::green()));
        let text = "Press n to create one of these";
        assert_eq!(parts(&labelled(text), text).len(), 1, "a sentence");
    }
}
