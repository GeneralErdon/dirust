//! TOML text → [`Template`], collecting every issue (spec §6.8).

use std::collections::BTreeSet;

use globset::GlobBuilder;
use toml::{Table, Value};

use super::name_pattern::NamePattern;
use super::pattern::{PathPattern, PatternIssue};
use super::{Fallback, Issue, Matcher, Rule, Severity, Template, Var};
use crate::classify::Category;

const TOP_KEYS: [&str; 5] = ["name", "description", "vars", "rules", "fallback"];
const VAR_KEYS: [&str; 3] = ["prompt", "required", "default"];
const RULE_KEYS: [&str; 2] = ["match", "path"];
const MATCH_KEYS: [&str; 6] = [
    "category",
    "extensions",
    "glob",
    "min_size",
    "max_size",
    "name",
];
const BUILTIN_PLACEHOLDERS: [&str; 7] = [
    "year",
    "month",
    "day",
    "month_name",
    "category",
    "ext",
    "stem",
];

/// Parse and validate a template.
///
/// `Ok` carries the template and its warnings; `Err` carries every issue,
/// errors and warnings together.
pub fn parse_template(text: &str) -> Result<(Template, Vec<Issue>), Vec<Issue>> {
    let table = match toml::from_str::<Table>(text) {
        Ok(table) => table,
        Err(e) => {
            let (line, column) = e
                .span()
                .map_or((None, None), |span| line_col(text, span.start));
            let mut issue = Issue::error("syntax", "", e.message().to_owned());
            issue.line = line;
            issue.column = column;
            return Err(vec![issue]);
        }
    };
    let mut v = Validator::default();
    let template = v.template(&table);
    if v.issues.iter().any(|i| i.severity == Severity::Error) {
        return Err(v.issues);
    }
    match template {
        Some(template) => Ok((template, v.issues)),
        None => Err(v.issues),
    }
}

fn line_col(text: &str, offset: usize) -> (Option<usize>, Option<usize>) {
    let offset = offset.min(text.len());
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(1, |l| l.chars().count() + 1);
    (Some(line), Some(column))
}

/// A rule as parsed: each part is `None` when it had errors.
struct RawRule {
    index: usize,
    matcher: Option<Matcher>,
    path: Option<PathPattern>,
    /// The `match.name` pattern, when present and valid.
    name: Option<NamePattern>,
}

#[derive(Default)]
struct Validator {
    issues: Vec<Issue>,
}

impl Validator {
    fn error(&mut self, code: &'static str, location: impl Into<String>, msg: impl Into<String>) {
        self.issues.push(Issue::error(code, location, msg));
    }

    fn unknown_keys(&mut self, table: &Table, known: &[&str], prefix: &str) {
        for key in table.keys().filter(|k| !known.contains(&k.as_str())) {
            let location = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            self.error(
                "unknown_key",
                location,
                format!("unknown key `{key}` (known: {})", known.join(", ")),
            );
        }
    }

    fn string<'t>(&mut self, table: &'t Table, key: &str, location: &str) -> Option<&'t str> {
        match table.get(key) {
            None => None,
            Some(Value::String(s)) => Some(s),
            Some(_) => {
                self.error("syntax", location, format!("`{key}` must be a string"));
                None
            }
        }
    }

    fn pattern(&mut self, text: &str, location: &str) -> Option<PathPattern> {
        PathPattern::parse(text)
            .map_err(|issues| {
                for PatternIssue { code, message } in issues {
                    self.error(code, location, message);
                }
            })
            .ok()
    }

    fn template(&mut self, table: &Table) -> Option<Template> {
        self.unknown_keys(table, &TOP_KEYS, "");
        let name = self.string(table, "name", "name").map(str::to_owned);
        if !table.contains_key("name") {
            self.error("syntax", "name", "missing `name`");
        }
        let description = self
            .string(table, "description", "description")
            .unwrap_or_default()
            .to_owned();
        let vars = self.vars(table.get("vars"));
        let rules = self.rules(table.get("rules"));
        let fallback = self.fallback(table.get("fallback"));

        self.check_variables(&vars, &rules, fallback.as_ref());
        self.check_unreachable(&rules);

        let rules = rules
            .into_iter()
            .map(|r| {
                Some(Rule {
                    matcher: r.matcher?,
                    path: r.path?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Template {
            name: name?,
            description,
            vars,
            rules,
            fallback: fallback?,
        })
    }

    fn vars(&mut self, value: Option<&Value>) -> Vec<Var> {
        let Some(value) = value else {
            return Vec::new();
        };
        let Value::Table(table) = value else {
            self.error("syntax", "vars", "`vars` must be a table of variables");
            return Vec::new();
        };
        let mut vars = Vec::new();
        for (name, spec) in table {
            let location = format!("vars.{name}");
            if !is_var_name(name) {
                self.error(
                    "syntax",
                    &location,
                    format!("invalid variable name `{name}` (lowercase letters, digits and _)"),
                );
                continue;
            }
            if BUILTIN_PLACEHOLDERS.contains(&name.as_str()) {
                self.error(
                    "syntax",
                    &location,
                    format!("`{name}` is a built-in placeholder and cannot be a variable"),
                );
                continue;
            }
            let Value::Table(spec) = spec else {
                self.error("syntax", &location, "a variable must be a table");
                continue;
            };
            self.unknown_keys(spec, &VAR_KEYS, &location);
            let prompt = self
                .string(spec, "prompt", &format!("{location}.prompt"))
                .unwrap_or(name)
                .to_owned();
            let default = self
                .string(spec, "default", &format!("{location}.default"))
                .map(str::to_owned);
            let required = match spec.get("required") {
                None => default.is_none(),
                Some(Value::Boolean(b)) => *b,
                Some(_) => {
                    self.error(
                        "syntax",
                        format!("{location}.required"),
                        "`required` must be true or false",
                    );
                    default.is_none()
                }
            };
            vars.push(Var {
                name: name.clone(),
                prompt,
                required,
                default,
            });
        }
        vars
    }

    /// Every rule, with whatever parts parsed cleanly.
    fn rules(&mut self, value: Option<&Value>) -> Vec<RawRule> {
        let items = match value {
            Some(Value::Array(items)) if !items.is_empty() => items,
            Some(Value::Array(_)) | None => {
                self.error(
                    "syntax",
                    "rules",
                    "at least one `[[rules]]` entry is needed",
                );
                return Vec::new();
            }
            Some(_) => {
                self.error("syntax", "rules", "`rules` must be an array of tables");
                return Vec::new();
            }
        };
        items
            .iter()
            .enumerate()
            .map(|(i, item)| self.rule(i, item))
            .collect()
    }

    fn rule(&mut self, index: usize, item: &Value) -> RawRule {
        let location = format!("rules[{index}]");
        let Value::Table(table) = item else {
            self.error("syntax", &location, "a rule must be a table");
            return RawRule {
                index,
                matcher: None,
                path: None,
                name: None,
            };
        };
        self.unknown_keys(table, &RULE_KEYS, &location);
        let mut name = None;
        let matcher = match table.get("match") {
            None => Some(Matcher::default()),
            Some(Value::Table(m)) => self.matcher(m, &format!("{location}.match"), &mut name),
            Some(_) => {
                self.error(
                    "syntax",
                    format!("{location}.match"),
                    "`match` must be a table",
                );
                None
            }
        };
        let path_location = format!("{location}.path");
        let path = match self.string(table, "path", &path_location) {
            Some(text) => self.pattern(text, &path_location),
            None => {
                if !table.contains_key("path") {
                    self.error("syntax", &path_location, "missing `path`");
                }
                None
            }
        };
        RawRule {
            index,
            matcher,
            path,
            name,
        }
    }

    /// `name_out` receives the `match.name` pattern when it is valid, even
    /// if other conditions have errors, so its captures can be checked.
    fn matcher(
        &mut self,
        table: &Table,
        location: &str,
        name_out: &mut Option<NamePattern>,
    ) -> Option<Matcher> {
        let before = self.issues.len();
        self.unknown_keys(table, &MATCH_KEYS, location);
        let mut matcher = Matcher::default();
        let name_at = format!("{location}.name");
        if let Some(text) = self.string(table, "name", &name_at) {
            match NamePattern::parse(text) {
                Ok(p) => *name_out = Some(p),
                Err(issues) => {
                    for PatternIssue { code, message } in issues {
                        self.error(code, &name_at, message);
                    }
                }
            }
        }
        matcher.name = name_out.clone();
        if let Some(value) = table.get("category") {
            let at = format!("{location}.category");
            for key in self.string_list(value, &at) {
                match Category::parse(&key) {
                    Some(c) => matcher.categories.push(c),
                    None => self.error(
                        "unknown_category",
                        &at,
                        format!(
                            "unknown category `{key}` (known: {})",
                            Category::ALL.map(Category::as_str).join(", ")
                        ),
                    ),
                }
            }
        }
        if let Some(value) = table.get("extensions") {
            let at = format!("{location}.extensions");
            matcher.extensions = self
                .string_list(value, &at)
                .into_iter()
                .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                .collect();
        }
        let glob_at = format!("{location}.glob");
        if let Some(glob) = self.string(table, "glob", &glob_at) {
            match GlobBuilder::new(glob)
                .case_insensitive(true)
                .literal_separator(true)
                .build()
            {
                // `compile_matcher` panics on globs too big to compile; the
                // set builder reports the same failure as an error.
                Ok(g) => match globset::GlobSetBuilder::new().add(g).build() {
                    Ok(set) => matcher.glob = Some(set),
                    Err(e) => self.error("invalid_glob", &glob_at, format!("invalid glob: {e}")),
                },
                Err(e) => self.error("invalid_glob", &glob_at, format!("invalid glob: {e}")),
            }
        }
        matcher.min_size = self.size(table.get("min_size"), &format!("{location}.min_size"));
        matcher.max_size = self.size(table.get("max_size"), &format!("{location}.max_size"));
        (self.issues.len() == before).then_some(matcher)
    }

    fn string_list(&mut self, value: &Value, location: &str) -> Vec<String> {
        match value {
            Value::String(s) => vec![s.clone()],
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(s) => out.push(s.clone()),
                        _ => self.error("syntax", location, "expected a list of strings"),
                    }
                }
                out
            }
            _ => {
                self.error("syntax", location, "expected a string or a list of strings");
                Vec::new()
            }
        }
    }

    fn size(&mut self, value: Option<&Value>, location: &str) -> Option<u64> {
        let parsed = match value? {
            Value::Integer(n) => u64::try_from(*n).ok(),
            Value::String(s) => parse_size(s),
            _ => None,
        };
        if parsed.is_none() {
            self.error(
                "invalid_size",
                location,
                "expected bytes as an integer or a string such as \"10MB\" or \"1.5GiB\"",
            );
        }
        parsed
    }

    /// `None` when the fallback had errors.
    fn fallback(&mut self, value: Option<&Value>) -> Option<Fallback> {
        let Some(value) = value else {
            return Some(Fallback::Skip);
        };
        let Value::Table(table) = value else {
            self.error("syntax", "fallback", "`fallback` must be a table");
            return None;
        };
        self.unknown_keys(table, &["action", "path"], "fallback");
        match (table.get("action"), table.get("path")) {
            (Some(Value::String(a)), None) if a == "skip" => Some(Fallback::Skip),
            (None, Some(Value::String(text))) => {
                self.pattern(text, "fallback.path").map(Fallback::Path)
            }
            (Some(_), Some(_)) => {
                self.error(
                    "syntax",
                    "fallback",
                    "use either `action = \"skip\"` or `path`, not both",
                );
                None
            }
            (Some(_), None) => {
                self.error(
                    "syntax",
                    "fallback.action",
                    "the only fallback action is \"skip\"",
                );
                None
            }
            (None, Some(_)) => {
                self.error("syntax", "fallback.path", "`path` must be a string");
                None
            }
            (None, None) => {
                self.error("syntax", "fallback", "set `action = \"skip\"` or a `path`");
                None
            }
        }
    }

    fn check_variables(&mut self, vars: &[Var], rules: &[RawRule], fallback: Option<&Fallback>) {
        let declared: BTreeSet<&str> = vars.iter().map(|v| v.name.as_str()).collect();
        let mut used = BTreeSet::new();
        let rule_captures: Vec<Vec<&str>> = rules
            .iter()
            .map(|r| r.name.iter().flat_map(NamePattern::capture_names).collect())
            .collect();
        let mut patterns: Vec<(String, &PathPattern, Option<&Vec<&str>>)> = rules
            .iter()
            .zip(&rule_captures)
            .filter_map(|(r, caps)| {
                r.path
                    .as_ref()
                    .map(|p| (format!("rules[{}].path", r.index), p, Some(caps)))
            })
            .collect();
        if let Some(Fallback::Path(p)) = fallback {
            patterns.push(("fallback.path".to_owned(), p, None));
        }
        let no_captures = Vec::new();
        for rule in rules {
            let Some(name) = &rule.name else { continue };
            for capture in name.capture_names().filter(|c| declared.contains(c)) {
                self.error(
                    "capture_shadows_variable",
                    format!("rules[{}].match.name", rule.index),
                    format!("the capture `{capture}` has the name of a declared variable; rename one of them"),
                );
            }
            let dates = name.date_captures();
            if let (true, Some(path)) = (dates.year, &rule.path) {
                let (month, day) = path.uses_month_day();
                if (month && !dates.month) || (day && !dates.day) {
                    self.error(
                        "date_capture_incomplete",
                        format!("rules[{}].path", rule.index),
                        "the date comes from the file name here, so every date placeholder in the path needs its capture (`{month:d2}`, `{day:d2}`)",
                    );
                }
            }
        }
        for (location, pattern, captures) in patterns {
            let captures = captures.unwrap_or(&no_captures);
            for var in pattern.variables() {
                if captures.contains(&var) {
                    continue;
                }
                used.insert(var.to_owned());
                if !declared.contains(var) {
                    self.error(
                        "undeclared_variable",
                        &location,
                        format!("`{{{var}}}` is not a placeholder; declare it under [vars.{var}]"),
                    );
                }
            }
        }
        for var in vars.iter().filter(|v| !used.contains(&v.name)) {
            self.issues.push(Issue::warning(
                "unused_variable",
                format!("vars.{}", var.name),
                format!("variable `{}` is never used in a path", var.name),
            ));
        }
    }

    fn check_unreachable(&mut self, rules: &[RawRule]) {
        let first_catch_all = rules
            .iter()
            .find(|r| r.matcher.as_ref().is_some_and(Matcher::is_catch_all))
            .map(|r| r.index);
        if let Some(first) = first_catch_all {
            for i in rules.iter().map(|r| r.index).filter(|i| *i > first) {
                self.issues.push(Issue::warning(
                    "unreachable_rule",
                    format!("rules[{i}]"),
                    format!("rule {i} never applies: rule {first} matches every file"),
                ));
            }
        }
    }
}

fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Parse a size: `512`, `"10MB"`, `"1.5GiB"`, `"1 kB"`. Decimal (kB MB GB TB)
/// and binary (KiB MiB GiB TiB) units, case-insensitive; `KB` means 1000.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let multiplier: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return None,
    };
    let (whole, frac) = match number.split_once('.') {
        Some((w, f)) => (w, f),
        None => (number, ""),
    };
    if whole.is_empty() || frac.contains('.') || (number.contains('.') && frac.is_empty()) {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let mut bytes = whole.checked_mul(multiplier)?;
    if !frac.is_empty() {
        // Exact integer arithmetic on at most 9 fractional digits.
        let digits = &frac[..frac.len().min(9)];
        let scale = 10u64.pow(u32::try_from(digits.len()).ok()?);
        let frac_value: u64 = digits.parse().ok()?;
        let extra = u128::from(frac_value) * u128::from(multiplier) / u128::from(scale);
        bytes = bytes.checked_add(u64::try_from(extra).ok()?)?;
    }
    Some(bytes)
}
