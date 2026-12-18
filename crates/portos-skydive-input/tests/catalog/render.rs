fn vk_name(k: Key) -> String {
    let name = match k.vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x10 => "Shift",
        0x11 => "Ctrl",
        0x12 => "Alt",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2E => "Delete",
        0x5B => "Win",
        0x70..=0x87 => return format!("F{}", k.vk - 0x6F),
        0x30..=0x39 | 0x41..=0x5A => return char::from(u8::try_from(k.vk).unwrap_or(b'?')).to_string(),
        0xBC => ",",
        other => return format!("vk{other:02X}"),
    };
    name.to_owned()
}

fn render(t: &Result<Translation, KeyError>) -> String {
    match t {
        Ok(Translation::Spotlight) => "spotlight".to_owned(),
        Ok(Translation::Combos(cs)) => cs
            .iter()
            .map(|c| c.modifiers.iter().copied().chain([c.key]).map(vk_name).collect::<Vec<_>>().join("+"))
            .collect::<Vec<_>>()
            .join(" then "),
        Err(KeyError::NoFnKey) => "error:fn".to_owned(),
        Err(KeyError::Refused(_)) => "error:refused".to_owned(),
        Err(KeyError::Unknown(_)) => "error:unknown".to_owned(),
    }
}
