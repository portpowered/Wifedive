//! The tool families of the server's commands, for usage statistics (`wd_tools`, plan §9.4): the
//! pump counts each `ready` command of a `computer.commands` batch (the other ops are previews of
//! it) and each `memory.update`. Only the command's type is read (and a hotkey's name, to tell
//! Spotlight); never its text, keys or points.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

/// How many tool families there are.
pub const TOOL_FAMILIES: usize = 11;

/// The tool family of a server command: the engine's own vocabulary, in the order the counts are
/// kept. The usage statistics (`wd_tools`) report the counts under these labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Pointer,
    Keyboard,
    Text,
    Scroll,
    Drag,
    Ink,
    Inspect,
    Review,
    Spotlight,
    Sleep,
    Memory,
}

impl Tool {
    /// Every family, in order.
    pub const ALL: &'static [Self] = &[
        Self::Pointer,
        Self::Keyboard,
        Self::Text,
        Self::Scroll,
        Self::Drag,
        Self::Ink,
        Self::Inspect,
        Self::Review,
        Self::Spotlight,
        Self::Sleep,
        Self::Memory,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Keyboard => "keyboard",
            Self::Text => "text",
            Self::Scroll => "scroll",
            Self::Drag => "drag",
            Self::Ink => "ink",
            Self::Inspect => "inspect",
            Self::Review => "review",
            Self::Spotlight => "spotlight",
            Self::Sleep => "sleep",
            Self::Memory => "memory",
        }
    }

    /// The family a label names.
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.label() == label)
    }
}

/// The family of a command of type `ty` (`computer.click`); `hotkey` is a `computer.hotkey`'s
/// name. `None`: not a tool (`computer.stop`, `computer.hangup`, a task command, an unknown type).
#[must_use]
pub fn family(ty: &str, hotkey: Option<&str>) -> Option<Tool> {
    let name = ty.strip_prefix("computer.")?;
    Some(match name {
        "move" | "click" | "teleport" => Tool::Pointer,
        "press" | "hold" | "release" => Tool::Keyboard,
        "hotkey" if hotkey == Some("spotlight") => Tool::Spotlight,
        "hotkey" => Tool::Keyboard,
        "text" => Tool::Text,
        "scroll" => Tool::Scroll,
        "drag" => Tool::Drag,
        "ink" | "box" | "fill" | "rect" | "line" | "circle" | "arc" | "polyline" | "label" | "canvas" | "platter" | "angle"
        | "annotations.clear" | "canvas.list" => Tool::Ink,
        "inspect" => Tool::Inspect,
        "confirm" | "confirm.cancel" => Tool::Review,
        "sleep" | "wait" => Tool::Sleep,
        _ => return None,
    })
}

/// The commands counted by family, shared by the pump (which counts) and the status (which reads).
#[derive(Debug, Default)]
pub struct ToolCounts([AtomicU64; TOOL_FAMILIES]);

impl ToolCounts {
    pub fn bump(&self, tool: Tool) {
        if let Some(c) = Tool::ALL.iter().position(|t| *t == tool).and_then(|i| self.0.get(i)) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counts the `ready` commands of a `computer.commands` text.
    pub fn tally_commands(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        let updates = v["updates"].as_array().map_or(&[][..], Vec::as_slice);
        for u in updates.iter().filter(|u| u["op"] == "ready") {
            let command = &u["command"];
            if let Some(tool) = command["type"].as_str().and_then(|ty| family(ty, command["name"].as_str())) {
                self.bump(tool);
            }
        }
    }

    /// The counts, in [`Tool::ALL`]'s order.
    #[must_use]
    pub fn snapshot(&self) -> [u64; TOOL_FAMILIES] {
        std::array::from_fn(|i| self.0[i].load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_command_type_has_its_family_and_spotlight_is_its_own() {
        assert_eq!(family("computer.click", None), Some(Tool::Pointer));
        assert_eq!(family("computer.hotkey", Some("spotlight")), Some(Tool::Spotlight));
        assert_eq!(family("computer.hotkey", Some("copy")), Some(Tool::Keyboard));
        assert_eq!(family("computer.circle", None), Some(Tool::Ink));
        assert_eq!(family("computer.confirm", None), Some(Tool::Review));
        assert_eq!(family("computer.wait", None), Some(Tool::Sleep));
        assert_eq!(family("computer.stop", None), None);
        assert_eq!(family("computer.task.finish", None), None);
        assert_eq!(family("memory.update", None), None);
    }

    #[test]
    fn only_ready_commands_are_counted() {
        let counts = ToolCounts::default();
        counts.tally_commands(
            r#"{"type":"computer.commands","batch_seq":1,"updates":[
                {"op":"begin","command_id":"a","command":{"type":"computer.click"}},
                {"op":"ready","command_id":"a","command":{"type":"computer.click"}},
                {"op":"ready","command_id":"b","command":{"type":"computer.text","text":"secret"}},
                {"op":"ready","command_id":"c","command":{"type":"computer.stop"}}]}"#,
        );
        let s = counts.snapshot();
        assert_eq!((s[0], s[2]), (1, 1), "pointer once (the begin is a preview), text once");
        assert_eq!(s.iter().sum::<u64>(), 2);
    }
}
