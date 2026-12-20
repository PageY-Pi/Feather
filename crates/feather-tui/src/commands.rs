//! Slash-command registry, palette suggestions and `/help` text.
//!
//! This module is intentionally dependency-free (std only) so it can be used by
//! both the prompt editor and the dialogs layer without pulling in app state.

/// A single slash command as advertised by the palette and `/help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Command name without the leading `/`, e.g. `"model"`.
    pub name: String,
    /// One short sentence, no trailing period.
    pub description: String,
    /// Argument hint such as `Some("<provider/model>")` when the command takes args.
    pub args: Option<&'static str>,
    /// One of `"Session"`, `"Model"`, `"View"`, `"Agent"`, `"System"`.
    pub group: &'static str,
    /// `true` for aliases that should not show up in the palette.
    pub hidden: bool,
}

impl SlashCommand {
    fn new(
        name: &str,
        description: &str,
        args: Option<&'static str>,
        group: &'static str,
        hidden: bool,
    ) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            args,
            group,
            hidden,
        }
    }

    /// `"/name"` — how the command is displayed in the palette.
    pub fn label(&self) -> String {
        format!("/{}", self.name)
    }

    /// `"/name <args>"` — how the command is displayed in `/help`.
    pub fn usage(&self) -> String {
        match self.args {
            Some(a) => format!("/{} {}", self.name, a),
            None => format!("/{}", self.name),
        }
    }
}

/// Group names that are legal for [`SlashCommand::group`].
#[cfg(test)]
pub const GROUPS: [&str; 5] = ["Session", "Model", "View", "Agent", "System"];
/// The full registry: visible commands first (in display order), then hidden aliases.
pub fn all() -> Vec<SlashCommand> {
    vec![
        // ---- Session -------------------------------------------------------
        SlashCommand::new("new", "start a fresh session", None, "Session", false),
        SlashCommand::new(
            "resume",
            "switch to another saved session",
            None,
            "Session",
            false,
        ),
        SlashCommand::new(
            "rename",
            "rename the current session",
            Some("<title>"),
            "Session",
            false,
        ),
        SlashCommand::new(
            "compact",
            "compact the conversation to free context",
            None,
            "Session",
            false,
        ),
        SlashCommand::new(
            "rewind",
            "restore the session to an earlier turn",
            None,
            "Session",
            false,
        ),
        SlashCommand::new(
            "snapshot",
            "show saved snapshot turns for this session",
            None,
            "Session",
            false,
        ),
        SlashCommand::new(
            "export",
            "export the session transcript",
            Some("<path>"),
            "Session",
            false,
        ),
        // ---- Model ---------------------------------------------------------
        SlashCommand::new(
            "model",
            "switch the model or open the model picker",
            Some("<provider/model>"),
            "Model",
            false,
        ),
        SlashCommand::new(
            "think",
            "set the reasoning effort for the current model",
            Some("<off|low|medium|high>"),
            "Model",
            false,
        ),
        // ---- Agent ---------------------------------------------------------
        SlashCommand::new(
            "agent",
            "switch the active agent",
            Some("<name>"),
            "Agent",
            false,
        ),
        SlashCommand::new(
            "skill",
            "run a skill from this project",
            Some("<name> [request]"),
            "Agent",
            false,
        ),
        // ---- View ----------------------------------------------------------
        SlashCommand::new(
            "tools",
            "list the tools available to the model",
            None,
            "View",
            false,
        ),
        SlashCommand::new(
            "thoughts",
            "toggle visibility of model reasoning",
            None,
            "View",
            false,
        ),
        SlashCommand::new(
            "grouping",
            "toggle grouping of exploration steps",
            None,
            "View",
            false,
        ),
        SlashCommand::new(
            "verbosity",
            "set transcript detail level",
            Some("<low|medium|high>"),
            "View",
            false,
        ),
        SlashCommand::new(
            "timestamps",
            "toggle message timestamps",
            None,
            "View",
            false,
        ),
        // ---- System --------------------------------------------------------
        SlashCommand::new("proxy", "choose the network route", None, "System", false),
        SlashCommand::new(
            "netlimit",
            "cap feather's download throughput",
            None,
            "System",
            false,
        ),
        SlashCommand::new(
            "status",
            "show model, session, context and cost",
            None,
            "System",
            false,
        ),
        SlashCommand::new(
            "cost",
            "show token usage and estimated cost",
            None,
            "System",
            false,
        ),
        SlashCommand::new("help", "show the list of commands", None, "System", false),
        SlashCommand::new("stop", "stop the running turn", None, "System", false),
        SlashCommand::new("quit", "exit feather", None, "System", false),
        // ---- Hidden aliases ------------------------------------------------
        SlashCommand::new(
            "sessions",
            "switch to another saved session",
            None,
            "Session",
            true,
        ),
        SlashCommand::new(
            "undo",
            "restore the session to an earlier turn",
            None,
            "Session",
            true,
        ),
        SlashCommand::new(
            "redo",
            "restore the session to an earlier turn",
            None,
            "Session",
            true,
        ),
        SlashCommand::new(
            "thinking",
            "set the reasoning effort for the current model",
            Some("<off|low|medium|high>"),
            "Model",
            true,
        ),
    ]
}

/// Case-insensitive lookup; strips a single leading `/`.
pub fn find(name: &str) -> Option<SlashCommand> {
    let needle = name.trim().strip_prefix('/').unwrap_or(name.trim());
    if needle.is_empty() {
        return None;
    }
    all()
        .into_iter()
        .find(|c| c.name.eq_ignore_ascii_case(needle))
}

/// Result of splitting a prompt line into a command token and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// Lowercased command name without the leading `/`.
    pub name: String,
    /// Trimmed remainder after the command token, `""` when there is none.
    pub rest: String,
}

/// Split `input` on the first whitespace.
///
/// Returns `None` unless the trimmed input starts with `/` and has at least one
/// character after the slash.
pub fn parse(input: &str) -> Option<Parsed> {
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/')?;
    let body = body.trim_start();
    let mut parts = body.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let rest = parts.next().unwrap_or("").trim().to_string();
    Some(Parsed { name, rest })
}

/// Case-insensitive prefix match.
fn is_prefix(query: &str, name: &str) -> bool {
    let q = query.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    n.starts_with(&q)
}

/// Case-insensitive substring match.
fn is_substring(query: &str, name: &str) -> bool {
    let q = query.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    n.contains(&q)
}

/// Case-insensitive in-order subsequence match.
fn is_fuzzy(query: &str, name: &str) -> bool {
    let mut chars = name.chars().flat_map(|c| c.to_lowercase());
    for qc in query.chars().flat_map(|c| c.to_lowercase()) {
        loop {
            match chars.next() {
                Some(nc) if nc == qc => break,
                Some(_) => continue,
                None => return false,
            }
        }
    }
    true
}

/// Palette suggestions for the current prompt text.
///
/// Only returns rows when `input` starts with `/` and contains no newline. The
/// typed command name (after `/`) is matched by case-insensitive prefix first,
/// then substring, then fuzzy subsequence; visible commands come before hidden
/// ones inside each tier. A query containing whitespace (the user is already
/// typing arguments) yields nothing.
pub fn suggestions(input: &str, limit: usize) -> Vec<(String, String)> {
    if limit == 0 {
        return Vec::new();
    }
    if !input.starts_with('/') || input.contains('\n') || input.contains('\r') {
        return Vec::new();
    }
    let query = &input[1..];
    if query.chars().any(char::is_whitespace) {
        return Vec::new();
    }

    let registry = all();
    let mut picked: Vec<&SlashCommand> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for visible_pass in [true, false] {
        for tier in 0..3u8 {
            for cmd in registry.iter() {
                if cmd.hidden == visible_pass {
                    continue; // first pass: visible only; second pass: hidden only
                }
                if seen.iter().any(|s| s == &cmd.name) {
                    continue;
                }
                if picked.len() >= limit {
                    break;
                }
                let matched = match tier {
                    0 => is_prefix(query, &cmd.name),
                    1 => is_substring(query, &cmd.name),
                    _ => is_fuzzy(query, &cmd.name),
                };
                if matched {
                    seen.push(cmd.name.clone());
                    picked.push(cmd);
                }
            }
        }
    }

    picked
        .into_iter()
        .map(|c| (c.label(), c.description.clone()))
        .collect()
}

/// `"/name  description"` lines for the `/help` dialog (visible commands only).
#[cfg(test)]
pub fn help_lines() -> Vec<String> {
    all()
        .into_iter()
        .filter(|c| !c.hidden)
        .map(|c| format!("{}  {}", c.usage(), c.description))
        .collect()
}

/// Palette rows: every visible command as `("/name", description)` in registry order.
pub fn palette_items() -> Vec<(String, String)> {
    all()
        .into_iter()
        .filter(|c| !c.hidden)
        .map(|c| (c.label(), c.description))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_requires_leading_slash() {
        assert!(parse("model").is_none());
        assert!(parse("").is_none());
        assert!(parse("  model gpt-4o").is_none());
        assert!(parse("/").is_none());
    }

    #[test]
    fn parse_splits_name_and_rest() {
        let p = parse("/model openai/gpt-4o").unwrap();
        assert_eq!(p.name, "model");
        assert_eq!(p.rest, "openai/gpt-4o");

        let p = parse("  /MODEL   anthropic/claude   ").unwrap();
        assert_eq!(p.name, "model");
        assert_eq!(p.rest, "anthropic/claude");

        let p = parse("/help").unwrap();
        assert_eq!(p.name, "help");
        assert_eq!(p.rest, "");

        let p = parse("/  help").unwrap();
        assert_eq!(p.name, "help");
        assert_eq!(p.rest, "");
    }

    #[test]
    fn parse_lowercases_name_only() {
        let p = parse("/ReName My Title Here").unwrap();
        assert_eq!(p.name, "rename");
        assert_eq!(p.rest, "My Title Here");
    }

    #[test]
    fn find_is_case_insensitive_and_strips_slash() {
        assert_eq!(find("model").unwrap().name, "model");
        assert_eq!(find("/model").unwrap().name, "model");
        assert_eq!(find("MODEL").unwrap().name, "model");
        assert_eq!(find("/MoDeL").unwrap().name, "model");
        assert!(find("nope").is_none());
        assert!(find("").is_none());
        assert!(find("/").is_none());
    }

    #[test]
    fn find_reaches_hidden_aliases() {
        let s = find("sessions").unwrap();
        assert!(s.hidden);
        assert_eq!(s.group, "Session");
        assert_eq!(
            find("undo").unwrap().description,
            "restore the session to an earlier turn"
        );
        assert_eq!(find("redo").unwrap().group, "Session");
        assert!(find("thinking").unwrap().hidden);
        assert_eq!(
            find("thinking").unwrap().args,
            Some("<off|low|medium|high>")
        );
    }

    #[test]
    fn suggestions_are_empty_without_slash() {
        assert!(suggestions("model", 10).is_empty());
        assert!(suggestions("", 10).is_empty());
        assert!(suggestions("hello /model", 10).is_empty());
    }

    #[test]
    fn suggestions_are_empty_when_typing_args() {
        assert!(suggestions("/model gpt", 10).is_empty());
        assert!(suggestions("/rename my title", 10).is_empty());
        assert!(suggestions("/model ", 10).is_empty());
    }

    #[test]
    fn suggestions_are_empty_on_newline() {
        assert!(suggestions("/mod\nel", 10).is_empty());
    }

    #[test]
    fn suggestions_respect_zero_limit() {
        assert!(suggestions("/", 0).is_empty());
        assert!(suggestions("/mo", 0).is_empty());
    }

    #[test]
    fn suggestions_prefix_matches_first_in_registry_order() {
        let s = suggestions("/mo", 10);
        assert_eq!(s[0].0, "/model");
        assert_eq!(s[0].1, "switch the model or open the model picker");
    }

    #[test]
    fn suggestions_label_has_no_args() {
        for (label, _) in suggestions("/", 100) {
            assert!(label.starts_with('/'));
            assert!(!label.contains(' '), "label must be /name only: {label}");
            assert!(!label.contains('<'), "label must not carry args: {label}");
        }
    }

    #[test]
    fn suggestions_include_fuzzy_matches() {
        // "rnm" is not a prefix or substring of "rename", only a subsequence.
        let names: Vec<String> = suggestions("/rnm", 10)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(names.iter().any(|n| n == "/rename"), "got {names:?}");
    }

    #[test]
    fn suggestions_put_visible_before_hidden() {
        // "s" prefixes "sessions" (hidden), "snapshot", "skill", "status", "stop".
        let names: Vec<String> = suggestions("/s", 100).into_iter().map(|(l, _)| l).collect();
        let hidden_pos = names.iter().position(|n| n == "/sessions").unwrap();
        let visible_pos = names.iter().position(|n| n == "/snapshot").unwrap();
        assert!(visible_pos < hidden_pos, "got {names:?}");
    }

    #[test]
    fn suggestions_are_deduplicated() {
        let names: Vec<String> = suggestions("/t", 100).into_iter().map(|(l, _)| l).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "got {names:?}");
    }

    #[test]
    fn suggestions_are_capped_to_limit() {
        let all_rows = suggestions("/", 100);
        assert!(all_rows.len() > 3);
        assert_eq!(suggestions("/", 3).len(), 3);
        assert_eq!(suggestions("/", 1).len(), 1);
        // limit larger than the candidate set just returns everything.
        assert_eq!(suggestions("/", 1000).len(), all_rows.len());
    }

    #[test]
    fn suggestions_handle_bare_slash() {
        let rows = suggestions("/", 100);
        let total = all().len();
        assert_eq!(rows.len(), total);
        // registry order preserved for the empty query
        let expected: Vec<String> = all().into_iter().map(|c| c.label()).collect();
        let got: Vec<String> = rows.into_iter().map(|(l, _)| l).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn help_lines_cover_visible_commands_only() {
        let visible = all().into_iter().filter(|c| !c.hidden).count();
        let lines = help_lines();
        assert_eq!(lines.len(), visible);
        assert!(lines.iter().any(|l| l.starts_with("/help  ")));
        assert!(!lines.iter().any(|l| l.starts_with("/sessions")));
        assert!(!lines.iter().any(|l| l.starts_with("/undo")));
        assert!(!lines.iter().any(|l| l.starts_with("/redo")));
        assert!(!lines.iter().any(|l| l.starts_with("/thinking")));
    }

    #[test]
    fn help_lines_show_argument_hints() {
        let lines = help_lines();
        let model = lines.iter().find(|l| l.starts_with("/model")).unwrap();
        assert!(model.contains("<provider/model>"), "got {model}");
        assert!(model.ends_with("switch the model or open the model picker"));
    }

    #[test]
    fn palette_items_match_visible_commands() {
        let items = palette_items();
        let visible = all().into_iter().filter(|c| !c.hidden).count();
        assert_eq!(items.len(), visible);
        assert_eq!(items[0].0, "/new");
        assert!(items.iter().all(|(label, _)| label.starts_with('/')));
        assert!(items.iter().all(|(_, desc)| !desc.ends_with('.')));
        assert!(!items.iter().any(|(label, _)| label.contains('\\')));
    }

    #[test]
    fn visible_commands_precede_hidden_aliases() {
        let reg = all();
        let first_hidden = reg.iter().position(|c| c.hidden);
        let last_visible = reg.iter().rposition(|c| !c.hidden);
        assert!(
            first_hidden.is_some(),
            "registry must contain hidden aliases"
        );
        assert!(
            first_hidden.unwrap() > last_visible.unwrap(),
            "visible commands must come before hidden aliases"
        );
    }

    #[test]
    fn groups_are_from_the_allowed_set() {
        for cmd in all() {
            assert!(
                GROUPS.contains(&cmd.group),
                "command `{}` has illegal group `{}`",
                cmd.name,
                cmd.group
            );
        }
    }

    #[test]
    fn names_are_unique_and_slash_free() {
        let reg = all();
        let mut names: Vec<String> = reg.iter().map(|c| c.name.clone()).collect();
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "duplicate command names");
        for cmd in &reg {
            assert!(!cmd.name.contains('/'), "`{}` contains a slash", cmd.name);
            assert!(!cmd.name.is_empty(), "empty command name");
            assert!(
                cmd.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "`{}` is not a plain lowercase token",
                cmd.name
            );
        }
    }

    #[test]
    fn descriptions_are_terse_imperatives() {
        for cmd in all() {
            assert!(
                !cmd.description.is_empty(),
                "`{}` has no description",
                cmd.name
            );
            assert!(
                !cmd.description.ends_with('.'),
                "`{}` description ends with a period",
                cmd.name
            );
            let first = cmd.description.chars().next().unwrap();
            assert!(
                !first.is_uppercase(),
                "`{}` description must start lowercase",
                cmd.name
            );
        }
    }

    #[test]
    fn required_commands_are_present() {
        let required = [
            "new",
            "resume",
            "sessions",
            "rename",
            "compact",
            "rewind",
            "snapshot",
            "undo",
            "redo",
            "export",
            "model",
            "think",
            "thinking",
            "agent",
            "skill",
            "proxy",
            "netlimit",
            "status",
            "cost",
            "tools",
            "thoughts",
            "grouping",
            "verbosity",
            "timestamps",
            "help",
            "stop",
            "quit",
        ];
        for name in required {
            assert!(find(name).is_some(), "missing command `{name}`");
        }
        assert_eq!(all().len(), required.len());
    }

    #[test]
    fn args_hints_are_present_where_required() {
        assert_eq!(find("rename").unwrap().args, Some("<title>"));
        assert_eq!(find("export").unwrap().args, Some("<path>"));
        assert_eq!(find("model").unwrap().args, Some("<provider/model>"));
        assert_eq!(find("agent").unwrap().args, Some("<name>"));
        assert_eq!(find("skill").unwrap().args, Some("<name> [request]"));
        assert_eq!(find("verbosity").unwrap().args, Some("<low|medium|high>"));
        assert_eq!(find("new").unwrap().args, None);
    }
}
