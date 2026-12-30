// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin's manifest says of the hooks of its program.

use kr_plugin_api::Hook;
use kr_plugin_api::manifest::{Fixed, Hooks};
use serde_json::Value;

pub enum Step {
    /// Tell the main process and don't wait for it, because the program goes on only once this hook
    /// has ended.
    Tell,
    /// Tell the main process. `wait`: a person decides, however long that takes. `then`: print
    /// this afterwards, if the session is there.
    Pass { wait: bool, then: Option<Value> },
}

/// What to do with this event, and what the main process hears of it besides the event itself.
/// None: this isn't the program that a person talks to.
pub fn read(rules: &Hooks, id: &str, event: &Value, since: u64) -> Option<(Step, Hook)> {
    let var = |name: &String| std::env::var(name).ok();
    for (name, values) in &rules.only_if {
        if std::env::var_os(name).is_some()
            && !var(name).is_some_and(|value| values.contains(&value))
        {
            return None;
        }
    }
    let name = event[&rules.name].as_str().unwrap_or_default().to_owned();
    let waits = rules.wait.contains(&name);
    let step = match rules.tell.contains(&name) && !waits {
        true => Step::Tell,
        false => Step::Pass {
            wait: waits,
            // Nobody but a person answers one that waits.
            then: rules
                .fixed
                .iter()
                .find(|fixed| !waits && fits(fixed, &name, event))
                .and_then(|fixed| serde_json::from_str(&fixed.print).ok()),
        },
    };
    let hook = Hook {
        id: id.to_owned(),
        name,
        pid: var(&rules.pid).and_then(|pid| pid.parse().ok()).unwrap_or_default(),
        env: rules.env.iter().filter_map(|name| Some((name.clone(), var(name)?))).collect(),
        since,
        waits,
    };
    Some((step, hook))
}

/// A question goes on to wait while an update is taken back, and is asked again there. A version from
/// before plugins reads in the event itself since when it waits, and of one that comes from a pane
/// also which process asks: without that it leaves it to the desk.
// Remove this once no computer can go back to a version from before plugins any more.
pub fn say_as_before(event: &mut Value, about: &Hook, panes_of: Option<&str>) {
    if !event.is_object() {
        return;
    }
    event["kr_asked"] = about.since.into();
    if let Some(panes) = panes_of.filter(|_| about.pid != 0) {
        event["kr_pid"] = about.pid.to_string().into();
        event["kr_panes_of"] = panes.into();
    }
}

fn fits(fixed: &Fixed, name: &str, event: &Value) -> bool {
    let field = |(field, like): (&String, &String)| {
        event[field].as_str().is_some_and(|text| is_like(text, like))
    };
    fixed.event == name && fixed.when.iter().all(field)
}

/// `*` in `like` stands for anything, and how the letters are written doesn't matter.
fn is_like(text: &str, like: &str) -> bool {
    let (text, like) = (text.to_lowercase(), like.to_lowercase());
    let mut parts = like.split('*');
    let start = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(start) else { return false };
    let Some(end) = parts.next_back() else { return rest.is_empty() };
    for part in parts {
        let Some((_, after)) = rest.split_once(part) else { return false };
        rest = after;
    }
    rest.ends_with(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_hook_is_read_by_its_plugins_rules() {
        let rules: Hooks = toml::from_str(
            r#"
            name = "event"
            pid = "NOBODY_SETS_THIS"
            tell = ["Drew"]
            wait = ["Ask"]
            [[fixed]]
            event = "Start"
            print = '{"say": "hello"}'
            [[fixed]]
            event = "Call"
            when = { tool = "mcp__*other*__*" }
            print = '{"no": true}'
            [[fixed]]
            event = "Ask"
            print = '{"yes": true}'
            "#,
        )
        .unwrap();
        let read = |event: Value| read(&rules, "1", &event, 5).unwrap();
        let (step, hook) = read(json!({"event": "Start"}));
        let hello = json!({"say": "hello"});
        assert!(matches!(step, Step::Pass { wait: false, then: Some(then) } if then == hello));
        assert_eq!((hook.name.as_str(), hook.pid, hook.waits), ("Start", 0, false));
        assert!(matches!(read(json!({"event": "Drew"})).0, Step::Tell));
        // Nothing in a file can say yes for a person.
        let (step, hook) = read(json!({"event": "Ask"}));
        assert!(matches!(step, Step::Pass { wait: true, then: None }) && hook.waits);
        for (tool, refused) in [
            ("mcp__other__ask", true),
            ("mcp__by_OTHER_way__ask", true),
            // The word is in what the tool does, not in whose it is.
            ("mcp__shop__find_other", false),
            ("other__", false),
            ("mcp__shop__ask", false),
        ] {
            let (step, _) = read(json!({"event": "Call", "tool": tool}));
            assert!(matches!(step, Step::Pass { then, .. } if then.is_some() == refused));
        }
    }

    #[test]
    fn a_question_also_says_what_a_version_from_before_plugins_reads() {
        let (id, name) = ("1".to_owned(), "Ask".to_owned());
        let about = Hook { id, name, pid: 77, env: Default::default(), since: 5, waits: true };
        let mut event = json!({"tool": "Bash"});
        say_as_before(&mut event, &about, None);
        // In front it is known by what is in front.
        assert_eq!(event, json!({"tool": "Bash", "kr_asked": 5}));
        say_as_before(&mut event, &about, Some("tmux"));
        let pane = json!({"tool": "Bash", "kr_asked": 5, "kr_pid": "77", "kr_panes_of": "tmux"});
        assert_eq!(event, pane);
    }
}
