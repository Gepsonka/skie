//! Parsing for the free-text fields of the "Run image" form. Pure functions, unit-tested.

/// `8080:80, 9090:90` or `8080:80 9090:90` -> `[(8080, 80), (9090, 90)]`. A bare `80` maps 80 -> 80.
pub fn parse_ports(input: &str) -> Result<Vec<(u16, u16)>, String> {
    input
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|item| {
            let port = |s: &str| s.trim().parse::<u16>().ok().filter(|p| *p > 0);
            let bad =
                || format!("invalid port mapping “{item}” (expected HOST:CONTAINER, e.g. 8080:80)");
            match item.split_once(':') {
                Some((host, container)) => Ok((
                    port(host).ok_or_else(bad)?,
                    port(container).ok_or_else(bad)?,
                )),
                None => port(item).map(|p| (p, p)).ok_or_else(bad),
            }
        })
        .collect()
}

/// `A=1, B=two` (comma or newline separated) -> `[("A","1"), ("B","two")]`.
pub fn parse_env(input: &str) -> Result<Vec<(String, String)>, String> {
    input
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| match item.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.to_owned())),
            _ => Err(format!(
                "invalid environment variable “{item}” (expected KEY=value)"
            )),
        })
        .collect()
}

/// Shell-like word splitting with single and double quotes.
pub fn split_command(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in input.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in command".into());
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        assert_eq!(
            parse_ports("8080:80, 9090:90").unwrap(),
            vec![(8080, 80), (9090, 90)]
        );
        assert_eq!(parse_ports("80").unwrap(), vec![(80, 80)]);
        assert_eq!(parse_ports("").unwrap(), vec![]);
        assert!(parse_ports("abc").is_err());
        assert!(parse_ports("0:80").is_err());
        assert!(parse_ports("70000:80").is_err());
    }

    #[test]
    fn env() {
        assert_eq!(
            parse_env("A=1, B=two words\nC=").unwrap(),
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "".into())
            ]
        );
        assert!(parse_env("novalue").is_err());
        assert!(parse_env("=x").is_err());
    }

    #[test]
    fn commands() {
        assert_eq!(
            split_command("sh -c 'echo hi; sleep 5'").unwrap(),
            vec!["sh", "-c", "echo hi; sleep 5"]
        );
        assert_eq!(split_command("  a   b ").unwrap(), vec!["a", "b"]);
        assert_eq!(split_command("x \"\"").unwrap(), vec!["x", ""]);
        assert!(split_command("echo 'oops").is_err());
        assert!(split_command("").unwrap().is_empty());
    }
}
