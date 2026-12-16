//! Declarative JSON-path expression engine for custom usage queries.
//!
//! Grammar (segments separated by `;`):
//! `[label:] [currency] expr [% | @]`
//! where `expr` supports JSON dot/index paths, numbers, `+ - * /` and
//! parentheses. There is no scripting: every expression is parsed and
//! evaluated here, never executed as code.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use serde_json::Value;

use super::types::{
    format_number, format_percent, ChannelQuotaItem,
};

#[derive(Clone, Debug)]
pub struct PlaceholderValues<'a> {
    pub api_key: Option<&'a str>,
    pub base_url: Option<&'a str>,
    pub access_token: Option<&'a str>,
    pub user_id: Option<&'a str>,
}

impl PlaceholderValues<'_> {
    fn lookup(&self, name: &str) -> Option<String> {
        match name {
            "apiKey" => Some(self.api_key.unwrap_or("").to_string()),
            "baseUrl" => Some(
                self.base_url
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('/')
                    .to_string(),
            ),
            "accessToken" => Some(self.access_token.unwrap_or("").to_string()),
            "userId" => Some(self.user_id.unwrap_or("").to_string()),
            _ => None,
        }
    }
}

/// Replace the supported `{{...}}` placeholders in one pass. Unknown
/// placeholders are left verbatim.
pub fn render_placeholders(template: &str, values: &PlaceholderValues<'_>) -> String {
    let mut output = String::with_capacity(template.len());
    let mut cursor = 0usize;
    while let Some(start_rel) = template[cursor..].find("{{") {
        let start = cursor + start_rel;
        output.push_str(&template[cursor..start]);
        let after_open = start + 2;
        let Some(end_rel) = template[after_open..].find("}}") else {
            output.push_str(&template[start..]);
            return output;
        };
        let end = after_open + end_rel;
        let name = template[after_open..end].trim();
        match values.lookup(name) {
            Some(replacement) => output.push_str(&replacement),
            None => output.push_str(&template[start..end + 2]),
        }
        cursor = end + 2;
    }
    output.push_str(&template[cursor..]);
    output
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Suffix {
    None,
    Percent,
    Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Number(f64),
    Path(String),
    Neg(Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
}

impl Expr {
    fn lone_path(&self) -> Option<&str> {
        match self {
            Expr::Path(path) => Some(path),
            _ => None,
        }
    }
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    _source: &'a str,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            chars: source.chars().collect(),
            pos: 0,
            _source: source,
        }
    }

    fn skip_whitespace(&mut self) {
        while self
            .chars
            .get(self.pos)
            .map(|ch| ch.is_whitespace())
            .unwrap_or(false)
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse(mut self) -> Result<Expr, String> {
        let expr = self.parse_expression()?;
        self.skip_whitespace();
        if let Some(ch) = self.peek() {
            return Err(format!("Unexpected character '{ch}' in expression"));
        }
        Ok(expr)
    }

    fn parse_expression(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_term()?;
        loop {
            self.skip_whitespace();
            let op = match self.peek() {
                Some('+') => BinaryOp::Add,
                Some('-') => BinaryOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_term()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_whitespace();
            let op = match self.peek() {
                Some('*') => BinaryOp::Mul,
                Some('/') => BinaryOp::Div,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        self.skip_whitespace();
        if self.peek() == Some('-') {
            self.pos += 1;
            let inner = self.parse_unary()?;
            return Ok(Expr::Neg(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        self.skip_whitespace();
        let Some(ch) = self.peek() else {
            return Err("Unexpected end of expression".to_string());
        };
        if ch == '(' {
            self.pos += 1;
            let inner = self.parse_expression()?;
            self.skip_whitespace();
            if self.peek() != Some(')') {
                return Err("Missing closing parenthesis".to_string());
            }
            self.pos += 1;
            return Ok(inner);
        }
        if ch.is_ascii_digit() || ch == '.' {
            return self.parse_number();
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            return self.parse_path();
        }
        Err(format!("Unexpected character '{ch}' in expression"))
    }

    fn parse_number(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let mut seen_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.pos += 1;
            } else if ch == '.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        if text.is_empty() || text == "." {
            return Err("Invalid number in expression".to_string());
        }
        let value: f64 = text
            .parse()
            .map_err(|_| format!("Invalid number '{text}' in expression"))?;
        Ok(Expr::Number(value))
    }

    fn parse_path(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '[' || ch == ']' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let path: String = self.chars[start..self.pos].iter().collect();
        validate_path_syntax(&path)?;
        Ok(Expr::Path(path))
    }
}

fn validate_path_syntax(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("Empty path in expression".to_string());
    }
    if path.starts_with('.') || path.ends_with('.') || path.contains("..") {
        return Err(format!("Invalid path '{path}'"));
    }
    let chars: Vec<char> = path.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '[' {
            index += 1;
            let digit_start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if index == digit_start {
                return Err(format!("Invalid array index in path '{path}'"));
            }
            if index >= chars.len() || chars[index] != ']' {
                return Err(format!("Missing ']' in path '{path}'"));
            }
            index += 1;
        } else if ch == ']' {
            return Err(format!("Unexpected ']' in path '{path}'"));
        } else {
            index += 1;
        }
    }
    Ok(())
}

fn parse_expression(source: &str) -> Result<Expr, String> {
    Parser::new(source).parse()
}

fn step_into<'a>(current: &'a Value, key: &str) -> Result<&'a Value, String> {
    if let Some(array) = current.as_array() {
        let index: usize = key
            .parse()
            .map_err(|_| "Expected array index in path".to_string())?;
        return array
            .get(index)
            .ok_or_else(|| "Path index out of range".to_string());
    }
    if let Some(object) = current.as_object() {
        return object
            .get(key)
            .ok_or_else(|| "Path not found".to_string());
    }
    Err("Path not found".to_string())
}

fn lookup_path<'a>(root: &'a Value, path: &str) -> Result<&'a Value, String> {
    let mut current = root;
    for raw_segment in path.split('.') {
        if raw_segment.is_empty() {
            return Err("Empty path segment".to_string());
        }
        let (head, brackets) = split_segment_brackets(raw_segment)?;
        if !head.is_empty() {
            current = step_into(current, &head)?;
        }
        for index in brackets {
            current = step_into(current, &index)?;
        }
    }
    Ok(current)
}

fn split_segment_brackets(segment: &str) -> Result<(String, Vec<String>), String> {
    let Some(bracket_pos) = segment.find('[') else {
        return Ok((segment.to_string(), Vec::new()));
    };
    let head = &segment[..bracket_pos];
    let mut rest = &segment[bracket_pos..];
    let mut indices = Vec::new();
    while !rest.is_empty() {
        if !rest.starts_with('[') {
            return Err("Invalid path segment".to_string());
        }
        let Some(close_rel) = rest.find(']') else {
            return Err("Missing ']' in path".to_string());
        };
        let inner = &rest[1..close_rel];
        if inner.is_empty() || !inner.chars().all(|ch| ch.is_ascii_digit()) {
            return Err("Invalid array index in path".to_string());
        }
        indices.push(inner.to_string());
        rest = &rest[close_rel + 1..];
    }
    Ok((head.to_string(), indices))
}

fn number_from_value(value: &Value) -> Result<f64, String> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| "Value is not a finite number".to_string()),
        Value::String(text) => {
            let parsed: f64 = text
                .trim()
                .parse()
                .map_err(|_| "Value is not a number".to_string())?;
            if parsed.is_finite() {
                Ok(parsed)
            } else {
                Err("Value is not a finite number".to_string())
            }
        }
        _ => Err("Value is not a number".to_string()),
    }
}

fn evaluate_number(expr: &Expr, body: &Value) -> Result<f64, String> {
    let value = match expr {
        Expr::Number(number) => *number,
        Expr::Path(path) => {
            let resolved = lookup_path(body, path)?;
            number_from_value(resolved)?
        }
        Expr::Neg(inner) => -evaluate_number(inner, body)?,
        Expr::Binary(op, left, right) => {
            let lhs = evaluate_number(left, body)?;
            let rhs = evaluate_number(right, body)?;
            match op {
                BinaryOp::Add => lhs + rhs,
                BinaryOp::Sub => lhs - rhs,
                BinaryOp::Mul => lhs * rhs,
                BinaryOp::Div => {
                    if rhs == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    lhs / rhs
                }
            }
        }
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err("Expression result is not finite".to_string())
    }
}

fn timestamp_from_number(value: f64) -> Result<DateTime<Utc>, String> {
    if !value.is_finite() {
        return Err("Value is not a valid timestamp".to_string());
    }
    if value >= 1e11 {
        DateTime::<Utc>::from_timestamp_millis(value.round() as i64)
            .ok_or_else(|| "Value is not a valid timestamp".to_string())
    } else if value >= 1e9 {
        DateTime::<Utc>::from_timestamp(value.round() as i64, 0)
            .ok_or_else(|| "Value is not a valid timestamp".to_string())
    } else {
        Err("Value is not a unix timestamp".to_string())
    }
}

fn timestamp_from_value(value: &Value) -> Result<DateTime<Utc>, String> {
    match value {
        Value::Number(number) => {
            let raw = number
                .as_f64()
                .ok_or_else(|| "Value is not a valid timestamp".to_string())?;
            timestamp_from_number(raw)
        }
        Value::String(text) => timestamp_from_string(text),
        _ => Err("Value is not a valid timestamp".to_string()),
    }
}

fn timestamp_from_string(raw: &str) -> Result<DateTime<Utc>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("Value is not a valid timestamp".to_string());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Ok(parsed.with_timezone(&Utc));
    }
    if let Ok(number) = text.parse::<f64>() {
        return timestamp_from_number(number);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S") {
        return local_naive_to_utc(naive);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S") {
        return local_naive_to_utc(naive);
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| "Value is not a valid timestamp".to_string())?;
        return local_naive_to_utc(naive);
    }
    Err("Value is not a valid timestamp".to_string())
}

fn local_naive_to_utc(naive: NaiveDateTime) -> Result<DateTime<Utc>, String> {
    Local
        .from_local_datetime(&naive)
        .single()
        .map(|local| local.with_timezone(&Utc))
        .ok_or_else(|| "Value is not a valid timestamp".to_string())
}

fn format_timestamp_display(timestamp: DateTime<Utc>) -> String {
    let local_time = timestamp.with_timezone(&Local);
    let now_local = Local::now();
    if local_time.date_naive() == now_local.date_naive() {
        local_time.format("%H:%M").to_string()
    } else if local_time.year() == now_local.year() {
        local_time.format("%m-%d").to_string()
    } else {
        local_time.format("%Y-%m-%d").to_string()
    }
}

fn timestamp_item(label: Option<String>, timestamp: DateTime<Utc>) -> ChannelQuotaItem {
    let resets_at = timestamp.to_rfc3339_opts(SecondsFormat::Secs, true);
    ChannelQuotaItem {
        kind: "text".to_string(),
        label,
        resets_at: Some(resets_at),
        display: Some(format_timestamp_display(timestamp)),
        ..Default::default()
    }
}

fn currency_unit_and_symbol(prefix: char) -> Option<(&'static str, &'static str)> {
    match prefix {
        '$' => Some(("USD", "$")),
        '¥' => Some(("CNY", "¥")),
        '€' => Some(("EUR", "€")),
        '£' => Some(("GBP", "£")),
        _ => None,
    }
}

struct SegmentOutcome {
    label: Option<String>,
    result: Result<ChannelQuotaItem, String>,
}

fn parse_segment(segment: &str) -> Result<(Option<String>, Option<char>, Suffix, Expr), String> {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return Err("Empty expression segment".to_string());
    }
    let (label, expression_text) = match trimmed.split_once(':') {
        Some((label, rest)) => {
            let expression_text = rest.trim();
            if expression_text.is_empty() {
                return Err("Empty expression after label".to_string());
            }
            let label = label.trim();
            (
                (!label.is_empty()).then(|| label.to_string()),
                expression_text,
            )
        }
        None => (None, trimmed),
    };
    let mut expression_text = expression_text.trim();
    let mut suffix = Suffix::None;
    if let Some(stripped) = expression_text.strip_suffix('%') {
        suffix = Suffix::Percent;
        expression_text = stripped.trim();
    } else if let Some(stripped) = expression_text.strip_suffix('@') {
        suffix = Suffix::Timestamp;
        expression_text = stripped.trim();
    }
    let mut currency = None;
    if let Some(first) = expression_text.chars().next() {
        if let Some((_, _)) = currency_unit_and_symbol(first) {
            if suffix != Suffix::None {
                return Err("Currency prefix cannot be combined with a suffix".to_string());
            }
            currency = Some(first);
            expression_text = expression_text[first.len_utf8()..].trim();
        }
    }
    if expression_text.is_empty() {
        return Err("Empty expression".to_string());
    }
    let expr = parse_expression(expression_text)?;
    Ok((label, currency, suffix, expr))
}

/// Validate syntax only (used when saving a path configuration).
pub fn validate_extract_expr(expr: &str) -> Result<(), String> {
    let segments: Vec<&str> = expr.split(';').filter(|s| !s.trim().is_empty()).collect();
    if segments.is_empty() {
        return Err("Extract expression cannot be empty".to_string());
    }
    for segment in segments {
        parse_segment(segment)?;
    }
    Ok(())
}

fn evaluate_segment(
    segment: &str,
    body: &Value,
) -> Result<SegmentOutcome, String> {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return Err("Empty expression segment".to_string());
    }
    // Parse the label first so even failed segments keep their label.
    let label = match trimmed.split_once(':') {
        Some((label, rest)) => {
            let rest_trimmed = rest.trim();
            if rest_trimmed.is_empty() {
                return Err("Empty expression after label".to_string());
            }
            let label = label.trim();
            (!label.is_empty()).then(|| label.to_string())
        }
        None => None,
    };
    let (_, currency, suffix, expr) = parse_segment(segment)?;
    let result = (|| -> Result<ChannelQuotaItem, String> {
        if suffix == Suffix::Timestamp {
            let timestamp = match expr.lone_path() {
                Some(path) => {
                    let resolved = lookup_path(body, path)?;
                    timestamp_from_value(resolved)?
                }
                None => timestamp_from_number(evaluate_number(&expr, body)?)?,
            };
            return Ok(timestamp_item(label.clone(), timestamp));
        }
        if let Some(prefix) = currency {
            let (unit, symbol) = currency_unit_and_symbol(prefix)
                .ok_or_else(|| "Unsupported currency prefix".to_string())?;
            let value = evaluate_number(&expr, body)?;
            return Ok(ChannelQuotaItem {
                kind: "balance".to_string(),
                label: label.clone(),
                remaining: Some(value),
                unit: Some(unit.to_string()),
                display: Some(format!("{symbol}{value:.2}")),
                ..Default::default()
            });
        }
        if suffix == Suffix::Percent {
            let ratio = evaluate_number(&expr, body)?;
            let percent = (ratio * 100.0).clamp(0.0, 100.0);
            return Ok(ChannelQuotaItem {
                kind: "window".to_string(),
                label: label.clone(),
                percent: Some(percent),
                display: Some(format_percent(percent)),
                ..Default::default()
            });
        }
        if let Some(path) = expr.lone_path() {
            let resolved = lookup_path(body, path)?;
            match resolved {
                Value::String(text) if text.trim().parse::<f64>().is_err() => {
                    let display = text.trim();
                    if display.is_empty() {
                        return Err("Text value is empty".to_string());
                    }
                    let display: String = display.chars().take(500).collect();
                    return Ok(ChannelQuotaItem::text(label.clone(), display));
                }
                _ => {
                    let value = number_from_value(resolved)?;
                    return Ok(ChannelQuotaItem {
                        kind: "balance".to_string(),
                        label: label.clone(),
                        remaining: Some(value),
                        display: Some(format!("{value:.2}")),
                        ..Default::default()
                    });
                }
            }
        }
        let value = evaluate_number(&expr, body)?;
        Ok(ChannelQuotaItem {
            kind: "balance".to_string(),
            label: label.clone(),
            remaining: Some(value),
            display: Some(format!("{value:.2}")),
            ..Default::default()
        })
    })();
    Ok(SegmentOutcome {
        label,
        result,
    })
}

/// Evaluate every `;`-separated segment against `body`. Failed segments render
/// a placeholder (`—` with `isValid = false`) as long as at least one other
/// segment succeeds; if every segment fails the whole expression errors.
pub fn evaluate_extract_expr(expr: &str, body: &Value) -> Result<Vec<ChannelQuotaItem>, String> {
    let segments: Vec<&str> = expr.split(';').filter(|s| !s.trim().is_empty()).collect();
    if segments.is_empty() {
        return Err("Extract expression cannot be empty".to_string());
    }
    let mut items = Vec::with_capacity(segments.len());
    let mut success_count = 0usize;
    let mut first_error: Option<String> = None;
    for segment in segments {
        let outcome = evaluate_segment(segment, body)?;
        match outcome.result {
            Ok(item) => {
                success_count += 1;
                items.push(item);
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error.clone());
                }
                items.push(ChannelQuotaItem::invalid_text(outcome.label, error));
            }
        }
    }
    if success_count == 0 {
        return Err(first_error.unwrap_or_else(|| "Extract expression failed".to_string()));
    }
    Ok(items)
}

/// Helper used by adapters that want the compact "37.5%" formatting for a
/// ratio expressed in percent units.
pub fn format_percent_display(percent: f64) -> String {
    format_percent(percent)
}

/// Format an arbitrary numeric sample with the same compact formatting used in
/// adapter displays.
pub fn format_number_display(number: f64) -> String {
    format_number(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_known_placeholders_and_keeps_unknown() {
        let values = PlaceholderValues {
            api_key: Some("sk-demo"),
            base_url: Some("https://relay.example.com/api/"),
            access_token: Some("tok-demo"),
            user_id: Some("7"),
        };
        let rendered = render_placeholders(
            "{{baseUrl}}/x?key={{apiKey}}&u={{ userId }}&t={{accessToken}}&unknown={{missing}}",
            &values,
        );
        assert_eq!(
            rendered,
            "https://relay.example.com/api/x?key=sk-demo&u=7&t=tok-demo&unknown={{missing}}"
        );
    }

    #[test]
    fn evaluates_labeled_currency_and_multiple_segments() {
        let body = json!({
            "data": {
                "total_available": 12.34,
                "quota": 500000,
                "balance_infos": [{"total_balance": "7.5"}]
            }
        });
        let items = evaluate_extract_expr(
            "余额: $data.total_available; data.balance_infos[0].total_balance; Wallet: $data.quota / 500000",
            &body,
        )
        .expect("expression should evaluate");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, "balance");
        assert_eq!(items[0].label.as_deref(), Some("余额"));
        assert_eq!(items[0].unit.as_deref(), Some("USD"));
        assert_eq!(items[0].remaining, Some(12.34));
        assert_eq!(items[0].display.as_deref(), Some("$12.34"));
        assert_eq!(items[1].kind, "balance");
        assert_eq!(items[1].remaining, Some(7.5));
        assert_eq!(items[1].display.as_deref(), Some("7.50"));
        assert_eq!(items[2].label.as_deref(), Some("Wallet"));
        assert_eq!(items[2].display.as_deref(), Some("$1.00"));
    }

    #[test]
    fn evaluates_percent_suffix_and_label() {
        let body = json!({"data": {"used": 3, "limit": 8}});
        let items = evaluate_extract_expr("5h: data.used / data.limit %", &body).unwrap();
        assert_eq!(items[0].kind, "window");
        assert_eq!(items[0].label.as_deref(), Some("5h"));
        assert!((items[0].percent.unwrap() - 37.5).abs() < 1e-9);
        assert_eq!(items[0].display.as_deref(), Some("37.5%"));
    }

    #[test]
    fn percent_display_matches_clamped_percent_value() {
        let body = json!({"over": 1.5, "under": -0.2});
        let items = evaluate_extract_expr("over: over %; under: under %", &body).unwrap();
        assert_eq!(items[0].percent, Some(100.0));
        assert_eq!(items[0].display.as_deref(), Some("100%"));
        assert_eq!(items[1].percent, Some(0.0));
        assert_eq!(items[1].display.as_deref(), Some("0%"));
    }

    #[test]
    fn evaluates_currency_prefixes_and_parentheses() {
        let body = json!({"a": 2, "b": 4});
        let items = evaluate_extract_expr("¥(a + b) * 2; €a; £b", &body).unwrap();
        assert_eq!(items[0].unit.as_deref(), Some("CNY"));
        assert_eq!(items[0].display.as_deref(), Some("¥12.00"));
        assert_eq!(items[1].unit.as_deref(), Some("EUR"));
        assert_eq!(items[2].unit.as_deref(), Some("GBP"));
    }

    #[test]
    fn evaluates_dotted_numeric_index_syntax() {
        let body = json!({"balance_infos": [{"total_balance": 9.5}]});
        let items = evaluate_extract_expr("balance_infos.0.total_balance", &body).unwrap();
        assert_eq!(items[0].remaining, Some(9.5));
    }

    #[test]
    fn lone_string_path_returns_text() {
        let body = json!({"data": {"plan": "Pro Plan"}});
        let items = evaluate_extract_expr("套餐: data.plan", &body).unwrap();
        assert_eq!(items[0].kind, "text");
        assert_eq!(items[0].label.as_deref(), Some("套餐"));
        assert_eq!(items[0].display.as_deref(), Some("Pro Plan"));
    }

    #[test]
    fn partial_failures_render_placeholder_and_keep_other_segments() {
        let body = json!({"ok": 3});
        let items = evaluate_extract_expr("A: ok; B: missing.path; C: ok / 0", &body).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, "balance");
        assert_eq!(items[1].kind, "text");
        assert_eq!(items[1].label.as_deref(), Some("B"));
        assert_eq!(items[1].display.as_deref(), Some("—"));
        assert_eq!(items[1].is_valid, Some(false));
        assert!(items[1].invalid_message.is_some());
        assert_eq!(items[2].display.as_deref(), Some("—"));
        assert_eq!(items[2].is_valid, Some(false));
    }

    #[test]
    fn all_failed_segments_error() {
        let body = json!({"ok": 3});
        let error = evaluate_extract_expr("missing.one; ok / 0", &body).unwrap_err();
        assert!(!error.is_empty());
        assert!(evaluate_extract_expr("   ", &body).is_err());
        assert!(evaluate_extract_expr("missing", &json!({})).is_err());
    }

    #[test]
    fn rejects_non_numeric_values_in_arithmetic() {
        let body = json!({"name": "hello"});
        assert!(evaluate_extract_expr("name + 1", &body).is_err());
        assert!(evaluate_extract_expr("$name", &body).is_err());
        assert!(evaluate_extract_expr("name %", &body).is_err());
    }

    #[test]
    fn parses_unix_seconds_and_milliseconds_timestamps() {
        let items = evaluate_extract_expr(
            "reset: data.sec @; data.ms @; data.iso @",
            &json!({
                "data": {
                    "sec": 1767225600,
                    "ms": 1767225600000i64,
                    "iso": "2026-01-01T00:00:00Z"
                }
            }),
        )
        .unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].resets_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(items[1].resets_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(items[2].resets_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(items[0].kind, "text");
        assert!(items[0].display.is_some());
    }

    #[test]
    fn rejects_small_numbers_as_timestamps() {
        assert!(evaluate_extract_expr("data.x @", &json!({"data": {"x": 123}})).is_err());
    }

    #[test]
    fn parses_local_datetime_and_date_strings_as_timestamps() {
        let items = evaluate_extract_expr(
            "data.a @; data.b @",
            &json!({"data": {"a": "2026-01-02 03:04:05", "b": "2026-01-02"}}),
        )
        .unwrap();
        assert!(items[0].resets_at.is_some());
        assert!(items[1].resets_at.is_some());
    }

    #[test]
    fn validate_extract_expr_checks_syntax() {
        assert!(validate_extract_expr("label: data.a / 2 %; $data.b").is_ok());
        assert!(validate_extract_expr("").is_err());
        assert!(validate_extract_expr("data.a +").is_err());
        assert!(validate_extract_expr("data..x").is_err());
        assert!(validate_extract_expr("$data.a %").is_err());
    }

    #[test]
    fn rejects_division_by_zero_and_non_finite() {
        assert!(evaluate_extract_expr("1 / 0", &json!({})).is_err());
        assert!(evaluate_extract_expr("0 / 0", &json!({})).is_err());
    }
}
