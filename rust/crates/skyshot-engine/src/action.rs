//! The action protocol: models write one small JSON object per action, and each
//! one runs the moment its closing brace arrives, while the rest is still streaming.
//! Plain text means any chat model works, with or without tool-calling support.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "a", rename_all = "lowercase")]
pub enum Action {
    Plan { t: String },
    /// Working something out before acting on it.
    Think { t: String },
    Click {
        /// By visible name, for a control that may not be on screen yet.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        e: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        /// "left" (default), "right" or "double"
        #[serde(default, skip_serializing_if = "Option::is_none")]
        b: Option<String>,
        /// What the model says is there, for a place on a picture that no list has a name for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        what: Option<String>,
    },
    Type {
        t: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        e: Option<u32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        enter: bool,
    },
    Key { k: String },
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dir: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        n: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        e: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
    },
    Drag { x: f64, y: f64, x2: f64, y2: f64 },
    Open { app: String },
    Url { u: String },
    Switch { w: String },
    Wait {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ms: Option<u64>,
        /// Until this text is there, however long that takes: a download, an upload, a result.
        #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        /// Until this text has gone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gone: Option<String>,
    },
    /// Brings a slider to exactly this value.
    Set { e: u32, to: f64 },
    /// Opens these one after another and keeps what each of them says.
    Read { e: Vec<u32> },
    /// The same step for each of these: open or tick it, and then press the button `then`.
    Each {
        e: Vec<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        then: Option<String>,
    },
    /// Counts for every row of a table how much of it is the same as in the row called `with`.
    Compare { with: String },
    /// Goes on only once this text is on screen.
    Expect { t: String },
    /// Asks for a screenshot.
    #[serde(alias = "screenshot", alias = "see")]
    Look {},
    Ask { q: String },
    Done {
        #[serde(default)]
        say: String,
    },
    Fail {
        #[serde(default)]
        say: String,
    },
}

impl Action {
    /// Actions that touch the computer, as opposed to talking to the user.
    pub fn acts(&self) -> bool {
        !matches!(
            self,
            Action::Plan { .. } | Action::Think { .. } | Action::Wait { .. } | Action::Expect { .. } | Action::Compare { .. } | Action::Look {} | Action::Ask { .. } | Action::Done { .. } | Action::Fail { .. }
        )
    }
}

/// The number in "35", "35%" or "35.0 dB".
pub fn number(s: &str) -> Option<f64> {
    let s = s.trim();
    let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(s.len());
    s[..end].parse().ok()
}

/// Finds complete top-level JSON objects in a token stream. Prose, code fences and
/// `<think>` blocks around them are ignored.
#[derive(Default)]
pub struct StreamParser {
    buf: String,
    pos: usize,
    start: Option<usize>,
    depth: u32,
    in_str: bool,
    esc: bool,
    thinking: bool,
}

impl StreamParser {
    pub fn feed(&mut self, chunk: &str) -> Vec<Result<Action, String>> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while self.pos < self.buf.len() {
            let rest = &self.buf[self.pos..];
            if self.thinking {
                match rest.find("</think>") {
                    Some(i) => {
                        self.pos += i + 8;
                        self.thinking = false;
                        continue;
                    }
                    None => break,
                }
            }
            let c = rest.chars().next().unwrap();
            if self.start.is_none() {
                if c == '<' {
                    if rest.starts_with("<think>") {
                        self.thinking = true;
                        self.pos += 7;
                        continue;
                    }
                    if "<think>".starts_with(rest) {
                        break; // the tag may be split across chunks
                    }
                }
                if c == '{' {
                    self.start = Some(self.pos);
                    self.depth = 1;
                    self.in_str = false;
                    self.esc = false;
                }
                self.pos += c.len_utf8();
                continue;
            }
            self.pos += c.len_utf8();
            if self.in_str {
                if self.esc {
                    self.esc = false;
                } else if c == '\\' {
                    self.esc = true;
                } else if c == '"' {
                    self.in_str = false;
                }
                continue;
            }
            match c {
                '"' => self.in_str = bare_name(&self.buf[..self.pos - 1]).is_none(),
                '{' => self.depth += 1,
                '}' => {
                    self.depth -= 1;
                    if self.depth == 0 {
                        let s = self.start.take().unwrap();
                        parse_object(&self.buf[s..self.pos], &mut out);
                    }
                }
                _ => {}
            }
        }
        out
    }
}

fn parse_object(src: &str, out: &mut Vec<Result<Action, String>>) {
    let fixed = fix_backslashes(src);
    let value: Value = match serde_json::from_str(&fixed).or_else(|e| serde_json::from_str(&quote_names(&fixed)).map_err(|_| e)) {
        Ok(v) => v,
        // Quoting the screen inside its own thoughts is no reason to lose what comes after.
        Err(_) if src.replace(' ', "").starts_with("{\"a\":\"think\"") => {
            let t = src.splitn(8, '"').nth(7).unwrap_or_default().trim_matches(|c| "\"}: ".contains(c));
            return out.push(Ok(Action::Think { t: t.into() }));
        }
        Err(e) => return out.push(Err(format!("invalid JSON ({e})"))),
    };
    // Notes a model writes to itself aren't actions, and aren't mistakes either.
    const MUSINGS: &[&str] = &["thought", "thoughts", "thinking", "reasoning", "observation", "comment", "note"];
    if value.as_object().is_some_and(|o| o.keys().all(|k| MUSINGS.contains(&k.as_str()))) {
        return;
    }
    // Some models insist on wrapping everything in {"actions": [...]}.
    if let Some(list) = value.get("actions").and_then(Value::as_array) {
        for v in list {
            out.push(read(v.clone()));
        }
        return;
    }
    out.push(read(value));
}

/// Where the name starts that `src` ends in, if it never got its first quote: `,e` or `{ clear`.
fn bare_name(src: &str) -> Option<usize> {
    let rest = src.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    (rest.len() < src.len() && rest.trim_end().ends_with([',', '{'])).then_some(rest.len())
}

/// Puts back the quote that small models drop in front of a name: {"t":"hi",e":81}.
fn quote_names(src: &str) -> String {
    let (mut out, mut in_str, mut esc) = (String::with_capacity(src.len() + 4), false, false);
    for c in src.chars() {
        if in_str {
            in_str = esc || c != '"';
            esc = !esc && c == '\\';
        } else if c == '"' {
            match bare_name(&out) {
                Some(at) => out.insert(at, '"'),
                None => in_str = true,
            }
        }
        out.push(c);
    }
    out
}

/// Some models fall back to the way they were taught to call tools, such as
/// {"name":"click","e":13} or {"name":"click","arguments":{"e":13}}.
fn read(mut v: Value) -> Result<Action, String> {
    const VERBS: &[&str] =
        &["plan", "think", "click", "type", "key", "scroll", "drag", "open", "url", "switch", "wait", "expect", "look", "read", "each", "set", "ask", "done", "fail"];
    if let Some(o) = v.as_object_mut().filter(|o| !o.contains_key("a")) {
        let verb = o.get("name").and_then(Value::as_str).filter(|n| VERBS.contains(n)).map(String::from);
        if let Some(verb) = verb {
            o.remove("name");
            for k in ["arguments", "parameters", "input"] {
                if let Some(Value::Object(inner)) = o.remove(k) {
                    o.extend(inner);
                }
            }
            o.insert("a".into(), verb.into());
        }
    }
    // "35%" is 35.
    if let Some(o) = v.as_object_mut().filter(|o| o.get("a").and_then(Value::as_str) == Some("set")) {
        if let Some(n) = o.get("to").and_then(Value::as_str).and_then(number) {
            o.insert("to".into(), n.into());
        }
    }
    // One number instead of a list is fine. Reading nothing in particular means the screen.
    if let Some(o) = v.as_object_mut().filter(|o| matches!(o.get("a").and_then(Value::as_str), Some("read" | "each"))) {
        match o.get("e") {
            Some(n @ Value::Number(_)) => {
                let list = Value::Array(vec![n.clone()]);
                o.insert("e".into(), list);
            }
            Some(Value::Array(l)) if !l.is_empty() => {}
            _ if o["a"] == "read" => return Ok(Action::Look {}),
            _ => {}
        }
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Models often write `C:\Users\new` without doubling the backslashes. JSON would reject
/// `\U` and turn `\n` into Enter, which in a file dialog submits half a path.
fn fix_backslashes(src: &str) -> String {
    let c: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len() + 8);
    let mut path = false;
    let mut i = 0;
    while i < c.len() {
        let next = c.get(i + 1).copied().unwrap_or(' ');
        if c[i] != '\\' {
            path &= c[i] != '"';
            out.push(c[i]);
            i += 1;
            continue;
        }
        let drive = i >= 2 && c[i - 1] == ':' && matches!(c[i - 2], 'C'..='H' | 'c'..='h') && (i < 3 || !c[i - 3].is_alphanumeric());
        path |= drive && next != '\\';
        let valid = matches!(next, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')
            || next == 'u' && c.get(i + 2..i + 6).is_some_and(|h| h.iter().all(char::is_ascii_hexdigit));
        if next == '\\' || next == '"' || valid && !path {
            out.extend([c[i], next]);
            i += 2;
        } else {
            out.push_str("\\\\");
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_thought_that_quotes_the_screen() {
        let got = StreamParser::default().feed("{\"a\":\"think\",\"t\":\"It shows \"Reply sent\". Done.\"}\n{\"a\":\"done\",\"say\":\"ok\"}\n");
        assert!(matches!(&got[0], Ok(Action::Think { t }) if t.starts_with("It shows")), "{got:?}");
        assert!(matches!(&got[1], Ok(Action::Done { .. })), "{got:?}");
    }

    #[test]
    fn takes_lists_of_things() {
        let got = StreamParser::default().feed(r#"{"a":"read","e":[3,4]}{"a":"read"}{"a":"each","e":7,"then":"Archive"}{"a":"wait","for":"Download complete"}{"a":"set","e":5,"to":"35%"}"#);
        let want = [
            Action::Read { e: vec![3, 4] },
            Action::Look {},
            Action::Each { e: vec![7], then: Some("Archive".into()) },
            Action::Wait { ms: None, until: Some("Download complete".into()), gone: None },
            Action::Set { e: 5, to: 35.0 },
        ];
        assert_eq!(got, want.map(Ok));
    }

    #[test]
    fn puts_back_a_dropped_quote() {
        let got = StreamParser::default().feed("{\"a\":\"type\",\"t\":\"Hi, I'm in.\",clear\":true,e\":81}\n{\"a\":\"look\"}\n");
        assert!(matches!(&got[0], Ok(Action::Type { t, e: Some(81), .. }) if t == "Hi, I'm in."), "{got:?}");
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn reads_tool_call_habits() {
        let mut p = StreamParser::default();
        let got = p.feed("<|message_model|>click<|content_invoke_tool_json|>{\"name\":\"click\",\"e\":13}<|end_message|>{\"name\":\"key\",\"arguments\":{\"k\":\"left\"}}{\"a\":\"click\",\"name\":\"type\"}");
        let click = |name: Option<&str>, e| Action::Click { name: name.map(String::from), e, x: None, y: None, b: None, what: None };
        assert_eq!(got, [Ok(click(None, Some(13))), Ok(Action::Key { k: "left".into() }), Ok(click(Some("type"), None))]);
    }

    fn all(chunks: &[&str]) -> Vec<Result<Action, String>> {
        let mut p = StreamParser::default();
        chunks.iter().flat_map(|c| p.feed(c)).collect()
    }

    #[test]
    fn emits_an_action_as_soon_as_its_brace_closes() {
        let mut p = StreamParser::default();
        assert!(p.feed("{\"a\":\"key\",\"k\":\"ct").is_empty());
        let got = p.feed("rl+t\"}\n{\"a\":\"ty");
        assert_eq!(got, vec![Ok(Action::Key { k: "ctrl+t".into() })]);
    }

    #[test]
    fn survives_byte_by_byte_streaming_and_unicode() {
        let src = "{\"a\":\"type\",\"t\":\"नमस्ते {\\\"x\\\"} é\",\"enter\":true}";
        let parts: Vec<String> = src.chars().map(|c| c.to_string()).collect();
        let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            all(&refs),
            vec![Ok(Action::Type { t: "नमस्ते {\"x\"} é".into(), name: None, e: None, clear: false, enter: true })]
        );
    }

    #[test]
    fn ignores_prose_fences_and_thinking() {
        let got = all(&[
            "<thi", "nk>maybe {\"a\":\"fail\"}</think>Sure!\n```json\n",
            "{\"a\":\"click\",\"e\":4}\n```",
        ]);
        assert_eq!(got, vec![Ok(Action::Click { name: None, e: Some(4), x: None, y: None, b: None, what: None })]);
    }

    #[test]
    fn windows_paths_survive_with_or_without_doubled_backslashes() {
        let typed = |src: &str| match all(&[src]).remove(0) {
            Ok(Action::Type { t, .. }) => t,
            other => panic!("{other:?}"),
        };
        assert_eq!(typed(r#"{"a":"type","t":"C:\Users\new\table.txt"}"#), r"C:\Users\new\table.txt");
        assert_eq!(typed(r#"{"a":"type","t":"C:\\Users\\new"}"#), r"C:\Users\new");
        assert_eq!(typed(r#"{"a":"type","t":"Dear Sam:\nHello \"there\" \u00e9"}"#), "Dear Sam:\nHello \"there\" é");
        assert_eq!(typed(r#"{"a":"type","t":"\d+\s"}"#), r"\d+\s");
    }

    #[test]
    fn notes_to_self_are_not_mistakes() {
        assert!(all(&["{\"thought\":\"open it\"}"]).is_empty());
        assert!(all(&["{\"action\":\"click\"}"])[0].is_err());
    }

    #[test]
    fn names_checks_and_looks() {
        let got = all(&[r#"{"a":"click","name":"Save"}{"a":"expect","t":"Saved"}{"a":"look"}"#]);
        assert_eq!(got[0], Ok(Action::Click { name: Some("Save".into()), e: None, x: None, y: None, b: None, what: None }));
        assert_eq!(got[1], Ok(Action::Expect { t: "Saved".into() }));
        assert_eq!(got[2], Ok(Action::Look {}));
        assert_eq!(all(&[r#"{"a":"read"}"#])[0], Ok(Action::Look {}), "reading nothing in particular is looking");
        // The model reads its own lines back, so they stay as short as it wrote them.
        assert_eq!(serde_json::to_string(got[0].as_ref().unwrap()).unwrap(), r#"{"a":"click","name":"Save"}"#);
    }

    #[test]
    fn a_reply_cut_short_never_runs_its_last_line() {
        assert_eq!(all(&["{\"a\":\"wait\"}\n{\"a\":\"click\",\"x\":640,\"y\":3"]).len(), 1);
    }

    #[test]
    fn unwraps_action_lists_and_reports_bad_ones() {
        let got = all(&["{\"actions\":[{\"a\":\"wait\"},{\"a\":\"explode\"}]}"]);
        assert_eq!(got[0], Ok(Action::Wait { ms: None, until: None, gone: None }));
        assert!(got[1].is_err());
    }
}
