//! `when` clauses for `contributes.menus`: a tiny boolean expression language evaluated against the
//! row a menu entry would act on.
//!
//! ```text
//! containerState == 'running' && !isWindows
//! imageInUse || imageSize > 1000000
//! ```
//!
//! * literals: `'text'`, `"text"`, numbers, `true`, `false`
//! * identifiers name context keys (letters, digits, `_`, `.`, `:`, `-`); a key that is not in the
//!   context is *undefined*, which is falsy and equal to nothing
//! * operators, loosest first: `||`, `&&`, `==` `!=`, `<` `<=` `>` `>=`, `!`, parentheses
//! * a bare value is truthy when it is `true`, a non-empty string or a non-zero number

use std::collections::BTreeMap;

use serde_json::Value as Json;

/// A context value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Num(f64),
    Str(String),
}

impl Value {
    fn truthy(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0,
            Self::Str(s) => !s.is_empty(),
        }
    }
}

/// Named values a `when` clause can read. A missing key is undefined.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Context(BTreeMap<String, Value>);

impl Context {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: impl Into<String>, value: Value) -> &mut Self {
        self.0.insert(key.into(), value);
        self
    }

    fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }
}

/// Why a `when` clause could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message} (at position {position})")]
pub struct ParseError {
    pub message: String,
    pub position: usize,
}

/// A parsed `when` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct When {
    expr: Expr,
}

impl When {
    /// Parses a `when` clause.
    ///
    /// # Errors
    ///
    /// A [`ParseError`] with the position of the first unexpected character or token, or of an
    /// unterminated expression.
    pub fn parse(source: &str) -> Result<Self, ParseError> {
        let tokens = tokenize(source)?;
        let mut parser = Parser {
            tokens,
            at: 0,
            end: source.len(),
        };
        let expr = parser.or()?;
        if let Some((tok, pos)) = parser.tokens.get(parser.at) {
            return Err(ParseError {
                message: format!("unexpected {}", tok.describe()),
                position: *pos,
            });
        }
        Ok(Self { expr })
    }

    /// Whether the clause holds in `context`.
    pub fn eval(&self, context: &Context) -> bool {
        self.expr.eval(context).as_ref().is_some_and(Value::truthy)
    }
}

// ---- syntax tree -------------------------------------------------------------------------------

/// Numbers are kept as bit patterns so the tree can be `Eq` (a `when` clause is part of
/// `MenuInfo`, which is compared in tests and for change detection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Num(u64);

impl Num {
    const fn new(n: f64) -> Self {
        Self(n.to_bits())
    }

    const fn get(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    Bool(bool),
    Num(Num),
    Str(String),
    Key(String),
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Cmp(Cmp, Box<Self>, Box<Self>),
}

impl Expr {
    /// `None` is "undefined".
    fn eval(&self, cx: &Context) -> Option<Value> {
        match self {
            Self::Bool(b) => Some(Value::Bool(*b)),
            Self::Num(n) => Some(Value::Num(n.get())),
            Self::Str(s) => Some(Value::Str(s.clone())),
            Self::Key(k) => cx.get(k).cloned(),
            Self::Not(e) => Some(Value::Bool(!e.eval(cx).as_ref().is_some_and(Value::truthy))),
            Self::And(a, b) => Some(Value::Bool(
                a.eval(cx).as_ref().is_some_and(Value::truthy)
                    && b.eval(cx).as_ref().is_some_and(Value::truthy),
            )),
            Self::Or(a, b) => Some(Value::Bool(
                a.eval(cx).as_ref().is_some_and(Value::truthy)
                    || b.eval(cx).as_ref().is_some_and(Value::truthy),
            )),
            Self::Cmp(op, a, b) => {
                let (a, b) = (a.eval(cx), b.eval(cx));
                Some(Value::Bool(compare(*op, a.as_ref(), b.as_ref())))
            }
        }
    }
}

fn compare(op: Cmp, a: Option<&Value>, b: Option<&Value>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        // Undefined equals nothing, not even itself, and is unordered; `!=` therefore holds.
        return op == Cmp::Ne;
    };
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => match op {
            // `total_cmp` is exact equality without tripping `float_cmp`.
            Cmp::Eq => x.total_cmp(y).is_eq(),
            Cmp::Ne => x.total_cmp(y).is_ne(),
            Cmp::Lt => x < y,
            Cmp::Le => x <= y,
            Cmp::Gt => x > y,
            Cmp::Ge => x >= y,
        },
        (Value::Str(x), Value::Str(y)) => match op {
            Cmp::Eq => x == y,
            Cmp::Ne => x != y,
            Cmp::Lt => x < y,
            Cmp::Le => x <= y,
            Cmp::Gt => x > y,
            Cmp::Ge => x >= y,
        },
        (Value::Bool(x), Value::Bool(y)) => match op {
            Cmp::Eq => x == y,
            Cmp::Ne => x != y,
            _ => false,
        },
        // Different types never match, and have no order.
        _ => op == Cmp::Ne,
    }
}

// ---- tokens ------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Str(String),
    Num(f64),
    Ident(String),
    Not,
    And,
    Or,
    Cmp(Cmp),
    Open,
    Close,
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Self::Str(s) => format!("string '{s}'"),
            Self::Num(n) => format!("number {n}"),
            Self::Ident(i) => format!("'{i}'"),
            Self::Not => "'!'".into(),
            Self::And => "'&&'".into(),
            Self::Or => "'||'".into(),
            Self::Cmp(_) => "a comparison".into(),
            Self::Open => "'('".into(),
            Self::Close => "')'".into(),
        }
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
}

fn tokenize(src: &str) -> Result<Vec<(Token, usize)>, ParseError> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let err = |message: &str, position: usize| ParseError {
        message: message.to_owned(),
        position,
    };
    while let Some(&(pos, c)) = chars.get(i) {
        let next = chars.get(i + 1).map(|&(_, n)| n);
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push((Token::Open, pos));
                i += 1;
            }
            ')' => {
                out.push((Token::Close, pos));
                i += 1;
            }
            '!' if next == Some('=') => {
                out.push((Token::Cmp(Cmp::Ne), pos));
                i += 2;
            }
            '!' => {
                out.push((Token::Not, pos));
                i += 1;
            }
            '=' if next == Some('=') => {
                out.push((Token::Cmp(Cmp::Eq), pos));
                i += 2;
            }
            '<' | '>' => {
                let or_equal = next == Some('=');
                let op = match (c, or_equal) {
                    ('<', false) => Cmp::Lt,
                    ('<', true) => Cmp::Le,
                    (_, false) => Cmp::Gt,
                    (_, true) => Cmp::Ge,
                };
                out.push((Token::Cmp(op), pos));
                i += if or_equal { 2 } else { 1 };
            }
            '&' if next == Some('&') => {
                out.push((Token::And, pos));
                i += 2;
            }
            '|' if next == Some('|') => {
                out.push((Token::Or, pos));
                i += 2;
            }
            '\'' | '"' => {
                let mut text = String::new();
                let mut j = i + 1;
                loop {
                    match chars.get(j) {
                        None => return Err(err("unterminated string", pos)),
                        Some(&(_, q)) if q == c => break,
                        Some(&(_, ch)) => text.push(ch),
                    }
                    j += 1;
                }
                out.push((Token::Str(text), pos));
                i = j + 1;
            }
            c if c.is_ascii_digit() => {
                let start = i;
                while chars
                    .get(i)
                    .is_some_and(|&(_, d)| d.is_ascii_digit() || d == '.')
                {
                    i += 1;
                }
                let text: String = chars
                    .get(start..i)
                    .unwrap_or_default()
                    .iter()
                    .map(|&(_, d)| d)
                    .collect();
                let n = text
                    .parse::<f64>()
                    .map_err(|_err| err("invalid number", pos))?;
                out.push((Token::Num(n), pos));
            }
            c if is_ident_char(c) => {
                let start = i;
                while chars.get(i).is_some_and(|&(_, d)| is_ident_char(d)) {
                    i += 1;
                }
                let text: String = chars
                    .get(start..i)
                    .unwrap_or_default()
                    .iter()
                    .map(|&(_, d)| d)
                    .collect();
                out.push((Token::Ident(text), pos));
            }
            _ => return Err(err(&format!("unexpected character '{c}'"), pos)),
        }
    }
    Ok(out)
}

// ---- parser ------------------------------------------------------------------------------------

struct Parser {
    tokens: Vec<(Token, usize)>,
    at: usize,
    /// Source length, for errors at the end of input.
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|(t, _)| t)
    }

    fn here(&self) -> usize {
        self.tokens.get(self.at).map_or(self.end, |&(_, p)| p)
    }

    fn eat(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn or(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.and()?;
        while self.eat(&Token::Or) {
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.equality()?;
        while self.eat(&Token::And) {
            left = Expr::And(Box::new(left), Box::new(self.equality()?));
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.relation()?;
        while let Some(&Token::Cmp(op @ (Cmp::Eq | Cmp::Ne))) = self.peek() {
            self.at += 1;
            left = Expr::Cmp(op, Box::new(left), Box::new(self.relation()?));
        }
        Ok(left)
    }

    fn relation(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.unary()?;
        while let Some(&Token::Cmp(op @ (Cmp::Lt | Cmp::Le | Cmp::Gt | Cmp::Ge))) = self.peek() {
            self.at += 1;
            left = Expr::Cmp(op, Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        if self.eat(&Token::Not) {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        let position = self.here();
        let Some(token) = self.tokens.get(self.at).map(|(t, _)| t.clone()) else {
            return Err(ParseError {
                message: "expected a value but the expression ended".into(),
                position,
            });
        };
        self.at += 1;
        match token {
            Token::Str(s) => Ok(Expr::Str(s)),
            Token::Num(n) => Ok(Expr::Num(Num::new(n))),
            Token::Ident(i) => Ok(match i.as_str() {
                "true" => Expr::Bool(true),
                "false" => Expr::Bool(false),
                _ => Expr::Key(i),
            }),
            Token::Open => {
                let inner = self.or()?;
                if !self.eat(&Token::Close) {
                    return Err(ParseError {
                        message: "expected ')'".into(),
                        position: self.here(),
                    });
                }
                Ok(inner)
            }
            other => Err(ParseError {
                message: format!("expected a value, found {}", other.describe()),
                position,
            }),
        }
    }
}

// ---- contexts for the menus Skie offers --------------------------------------------------------

/// The context for an entry of `menu`, built from the row's JSON (`arg`, the engine's object).
///
/// Every menu also gets `isWindows`, `isMac`, `isLinux` and `os`. `dashboard/container` adds
/// `containerName`, `containerImage`, `containerState` (`running`, `paused`, `created`, `exited`
/// or `other`), `containerRunning`, `containerPod` and `containerLabel.<name>` for each label.
/// `dashboard/image` adds `imageName`, `imageId`, `imageSize`, `imageInUse` and `imageDangling`.
pub fn menu_context(menu: &str, arg: &Json) -> Context {
    let mut cx = Context::new();
    cx.set("os", Value::Str(std::env::consts::OS.to_owned()));
    cx.set("isWindows", Value::Bool(cfg!(windows)));
    cx.set("isMac", Value::Bool(cfg!(target_os = "macos")));
    cx.set("isLinux", Value::Bool(cfg!(target_os = "linux")));
    let text = |key: &str| arg.get(key).and_then(Json::as_str).unwrap_or_default();
    let first = |key: &str| {
        arg.get(key)
            .and_then(Json::as_array)
            .and_then(|a| a.first())
            .and_then(Json::as_str)
            .unwrap_or_default()
    };
    match menu {
        "dashboard/container" => {
            let state = text("State").to_ascii_lowercase();
            let state = match state.as_str() {
                "running" | "paused" | "created" | "exited" => state,
                _ => "other".to_owned(),
            };
            cx.set("containerRunning", Value::Bool(state == "running"));
            cx.set("containerState", Value::Str(state));
            cx.set("containerName", Value::Str(first("Names").to_owned()));
            cx.set("containerImage", Value::Str(text("Image").to_owned()));
            cx.set("containerPod", Value::Str(text("PodName").to_owned()));
            if let Some(labels) = arg.get("Labels").and_then(Json::as_object) {
                for (name, value) in labels {
                    cx.set(
                        format!("containerLabel.{name}"),
                        Value::Str(value.as_str().unwrap_or_default().to_owned()),
                    );
                }
            }
        }
        "dashboard/image" => {
            let name = match first("RepoTags") {
                "" => first("Names"),
                tag => tag,
            };
            cx.set("imageName", Value::Str(name.to_owned()));
            cx.set("imageId", Value::Str(text("Id").to_owned()));
            cx.set(
                "imageSize",
                Value::Num(arg.get("Size").and_then(Json::as_f64).unwrap_or_default()),
            );
            cx.set(
                "imageInUse",
                Value::Bool(arg.get("Containers").and_then(Json::as_i64).unwrap_or(0) > 0),
            );
            cx.set(
                "imageDangling",
                Value::Bool(arg.get("Dangling").and_then(Json::as_bool).unwrap_or(false)),
            );
        }
        _ => {}
    }
    cx
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn holds(src: &str, cx: &Context) -> bool {
        When::parse(src).unwrap().eval(cx)
    }

    fn cx() -> Context {
        let mut cx = Context::new();
        cx.set("state", Value::Str("running".into()))
            .set("n", Value::Num(5.0))
            .set("on", Value::Bool(true))
            .set("off", Value::Bool(false))
            .set("empty", Value::Str(String::new()))
            .set("a.b-c:d", Value::Str("x".into()));
        cx
    }

    #[test]
    fn literals_and_bare_keys() {
        let c = cx();
        assert!(holds("true", &c));
        assert!(!holds("false", &c));
        assert!(holds("on", &c));
        assert!(!holds("off", &c));
        assert!(holds("state", &c), "a non-empty string is truthy");
        assert!(!holds("empty", &c), "an empty string is falsy");
        assert!(holds("n", &c));
        assert!(!holds("missing", &c), "an undefined key is falsy");
        assert!(holds("a.b-c:d == 'x'", &c), "keys may contain . - and :");
    }

    #[test]
    fn comparisons() {
        let c = cx();
        assert!(holds("state == 'running'", &c));
        assert!(holds("state == \"running\"", &c));
        assert!(holds("state != 'exited'", &c));
        assert!(!holds("state == 'exited'", &c));
        assert!(holds("n > 4 && n >= 5 && n < 6 && n <= 5", &c));
        assert!(!holds("n > 5", &c));
        assert!(holds("n == 5", &c));
        assert!(holds("'a' < 'b'", &c));
        assert!(holds("on == true", &c));
    }

    #[test]
    fn undefined_equals_nothing_and_types_do_not_mix() {
        let c = cx();
        assert!(!holds("missing == 'x'", &c));
        assert!(!holds("missing == missing", &c));
        assert!(holds("missing != 'x'", &c));
        assert!(!holds("n == '5'", &c), "a number is not its text");
        assert!(holds("n != '5'", &c));
        assert!(!holds("missing < 1", &c));
    }

    #[test]
    fn boolean_operators_and_precedence() {
        let c = cx();
        assert!(holds("!off", &c));
        assert!(!holds("!on", &c));
        assert!(holds("!!on", &c));
        assert!(holds("off || on", &c));
        assert!(!holds("off && on", &c));
        // && binds tighter than ||
        assert!(holds("on || off && off", &c));
        assert!(!holds("(on || off) && off", &c));
        // ! binds tighter than ==
        assert!(holds("!off == true", &c));
        assert!(holds("(state == 'running') && !(n < 3)", &c));
    }

    #[test]
    fn parse_errors_say_where() {
        for bad in [
            "", "state ==", "(on", "on)", "on &&", "== on", "'open", "on $ off", "1.2.3",
        ] {
            assert!(When::parse(bad).is_err(), "{bad:?} should not parse");
        }
        let e = When::parse("state == 'x' &&").unwrap_err();
        assert_eq!(e.position, "state == 'x' &&".len());
        let e = When::parse("on $ off").unwrap_err();
        assert_eq!(e.position, 3);
        assert!(e.to_string().contains("'$'"));
    }

    #[test]
    fn container_context() {
        let c = menu_context(
            "dashboard/container",
            &json!({
                "State": "Running", "Names": ["web"], "Image": "nginx", "PodName": "stack",
                "Labels": {"com.example.tier": "front"}
            }),
        );
        assert!(holds("containerState == 'running' && containerRunning", &c));
        assert!(holds(
            "containerName == 'web' && containerImage == 'nginx'",
            &c
        ));
        assert!(holds("containerPod == 'stack'", &c));
        assert!(holds("containerLabel.com.example.tier == 'front'", &c));
        assert!(!holds("containerLabel.nope", &c));
        let stopped = menu_context("dashboard/container", &json!({"State": "exited"}));
        assert!(holds(
            "!containerRunning && containerState == 'exited'",
            &stopped
        ));
        let odd = menu_context("dashboard/container", &json!({"State": "stopping"}));
        assert!(holds("containerState == 'other'", &odd));
    }

    #[test]
    fn image_context_and_platform() {
        let c = menu_context(
            "dashboard/image",
            &json!({"RepoTags": ["alpine:3.20"], "Id": "abc", "Size": 8000, "Containers": 2}),
        );
        assert!(holds("imageName == 'alpine:3.20' && imageInUse", &c));
        assert!(holds("imageSize > 1000 && !imageDangling", &c));
        let unused = menu_context(
            "dashboard/image",
            &json!({"Names": ["x"], "Dangling": true}),
        );
        assert!(holds(
            "!imageInUse && imageDangling && imageName == 'x'",
            &unused
        ));
        assert!(holds("isWindows || isMac || isLinux", &c));
        assert!(holds("os != ''", &c));
        // Unknown menus still get the platform keys.
        assert!(holds(
            "isWindows == isWindows || isMac || isLinux",
            &menu_context("x", &json!({}))
        ));
    }
}
