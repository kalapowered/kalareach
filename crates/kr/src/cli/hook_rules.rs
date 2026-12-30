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

fn fits(fixed: &Fixed, name: &str, event: &Value) -> bool {
    let field = |(field, like): (&String, &String)| {
        event[field].as_str().is_some_and(|text| is_like(text, like))
    };
    fixed.event == name && fixed.when.iter().all(field)
}

/// `*` at either end of `like` stands for anything.
fn is_like(text: &str, like: &str) -> bool {
    match (like.strip_prefix('*'), like.strip_suffix('*')) {
        (Some(end), Some(_)) => text.contains(end.strip_suffix('*').unwrap_or_default()),
        (Some(end), None) => text.ends_with(end),
        (None, Some(start)) => text.starts_with(start),
        (None, None) => text == like,
    }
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
            when = { tool = "*other*" }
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
        for (tool, refused) in [("an_other_one", true), ("this", false)] {
            let (step, _) = read(json!({"event": "Call", "tool": tool}));
            assert!(matches!(step, Step::Pass { then, .. } if then.is_some() == refused));
        }
    }
}
