use core::fmt::Write as _;

use serde_json::Value;

use super::number::read_f64;
use super::{FIELDS, JStr, Val, ws};
use crate::bounded::BumpArena;

fn accepts(s: &str) -> bool {
    Val::parse(s).is_ok()
}

/// Whether `serde_json` reads floats its default way, the way the core's reader copies. A workspace
/// build unifies in `float_roundtrip` (portos-skydive turns it on), which reads them differently,
/// so the float comparisons below only hold, and only run, without it.
fn serde_reads_floats_by_default() -> bool {
    serde_json::from_str::<f64>("1.7976931348623158e308").is_err()
}

fn serde_accepts(s: &str) -> bool {
    serde_json::from_str::<Value>(s).is_ok()
}

#[test]
fn members_skip_strings_and_nesting_and_the_last_duplicate_wins() {
    let t = r#" { "a" : "x\"}" , "b":[1,{"c":"]"}], "n": -1.5e3 ,"b":true } "#;
    let o = Val::parse(t).unwrap();
    assert_eq!(ws(t.as_bytes(), 0), o.span().0);
    let (s, e) = o.get("b").unwrap().span();
    assert_eq!(&t[s..e], "true", "the last duplicate wins");
    let (s, e) = o.get("n").unwrap().span();
    assert_eq!(&t[s..e], "-1.5e3");
    let (s, e) = o.get("a").unwrap().span();
    assert_eq!(&t[s..e], r#""x\"}""#);
    assert!(o.get("c").is_none());
    assert_eq!(o.members().count(), 4);
    assert!(Val::parse("{}").unwrap().get("a").is_none());
    assert!(Val::parse("[]").unwrap().get("a").is_none());
    assert_eq!(Val::parse("[]").unwrap().items().count(), 0);
    assert_eq!(Val::parse(r#"[1, "a,]" ,{"x":[2]}, null]"#).unwrap().items().count(), 4);
    // `null` is a value for `get`, absent for `field`.
    let o = Val::parse(r#"{"a":null}"#).unwrap();
    assert!(o.get("a").is_some_and(Val::is_null) && o.field("a").is_none());
    // Keys compare unescaped, as `serde_json`'s map does.
    let o = Val::parse(r#"{"t\u0079pe":"x","type":"y","\u0074ype":"z"}"#).unwrap();
    assert!(o.field("type").unwrap().as_str().unwrap().eq_str("z"));
}

/// Texts on both sides of the JSON grammar's edges.
const CASES: &[&str] = &[
    "",
    " ",
    "{}",
    " {} ",
    "[]",
    "{",
    "}",
    "[",
    "[1,]",
    "[,1]",
    "{\"a\":1,}",
    "{,}",
    "{\"a\"}",
    "{\"a\":}",
    "{\"a\" 1}",
    "{1:2}",
    "[1 2]",
    "{} {}",
    "{}x",
    "nul",
    "null",
    "nulll",
    "true",
    "trUe",
    "false",
    "falsey",
    "\"x\"",
    "\"x",
    "x",
    "0",
    "-0",
    "01",
    "-01",
    "1.",
    "1.5",
    ".5",
    "-",
    "+1",
    "1e",
    "1e+",
    "1e5",
    "1E-5",
    "1.5e+3",
    "1e400",
    "-1e400",
    "1e-400",
    "123456789012345678901234567890",
    "0x10",
    "Infinity",
    "NaN",
    "1.0e",
    "-.5",
    "2.",
    "[01]",
    "[-]",
    "\"\\u00e9\"",
    "\"\\uD83D\\uDE00\"",
    "\"\\uD83D\"",
    "\"\\uDE00\"",
    "\"\\uD83Dx\"",
    "\"\\uD83D\\u0041\"",
    "\"\\uD83D\\n\"",
    "\"\\u12\"",
    "\"\\u12G4\"",
    "\"\\x\"",
    "\"\\'\"",
    "\"\\/\\b\\f\\n\\r\\t\"",
    "\"a\tb\"",
    "\"a\nb\"",
    "\"\u{7f}\"",
    "\"\u{e9}\u{1F600}\"",
    "{\"a\":[{\"b\":[{}]}]}",
    "[[[]]]",
    "[[[]]",
    "[]]",
    "\u{feff}{}",
    "{\"a\":1}\n",
    "\t[\r\n]\t",
    "[1,\"2\",{\"3\":[4,null,true,false]}]",
    "[1e999]",
    "{\"\":0}",
    "[\"\\\"\"]",
    "[\"\\\\\"]",
    "\"\\\"",
    "[1]x",
    "[1]]",
    "{\"a\":1}}",
];

/// The validator agrees with `serde_json::from_str::<Value>` on what is JSON.
#[test]
fn accepts_exactly_what_serde_json_accepts() {
    for &c in CASES {
        assert_eq!(accepts(c), serde_accepts(c), "{c:?}");
    }
}

/// Numbers where `serde_json`'s range rule (a `u64` significand times a power of ten, built without
/// `float_roundtrip`) and the exact one disagree, just below and above `f64::MAX`, and other edges.
const NUMBERS: &[&str] = &[
    "1.7976931348623158e308",
    "17976931348623158e292",
    "0.17976931348623158e309",
    "-1.7976931348623158e308",
    "1.7976931348623157e308",
    "17976931348623157e292",
    "0.17976931348623157e309",
    "1.797693134862315e308",
    "1.7976931348623159e308",
    "1.797693134862316e308",
    "17976931348623159e292",
    "1.8e308",
    "1e308",
    "10e307",
    "0.1e309",
    "1e309",
    "4.9e-324",
    "2.4e-324",
    "1e-400",
    "0e99999999999",
    "0.0e99999999999",
    "1e99999999999",
    "1e-99999999999",
    "-0",
    "-0.0",
    "18446744073709551615",
    "18446744073709551616",
    "18446744073709551616.5",
    "184467440737095516150.1e-1",
    "-9223372036854775808",
    "-9223372036854775809",
    "123456789012345678901234567890e-10",
    "0.000000000000000000000000000001234567890123456789012",
];

/// Acceptance and every bit of the value agree with `serde_json` (as a `Value` and as an `f64`).
fn number_agrees(n: &str) {
    let theirs = serde_json::from_str::<Value>(n);
    let ours = Val::parse(n);
    assert_eq!(ours.is_ok(), theirs.is_ok(), "{n}");
    if let (Ok(v), Ok(want)) = (ours, theirs) {
        same(v, &want);
    }
    let f = serde_json::from_str::<f64>(n).ok().map(f64::to_bits);
    assert_eq!(read_f64(n.as_bytes()).map(f64::to_bits), f, "{n}");
}

/// The edge numbers above, then a seeded spread of long, short, fractional and exponent forms.
#[test]
fn numbers_read_as_serde_json_reads_them() {
    if !serde_reads_floats_by_default() {
        return;
    }
    for n in NUMBERS {
        number_agrees(n);
    }
    // The exact value is under `f64::MAX`, but `serde_json`'s product overflows: refused, as before.
    for n in &NUMBERS[..3] {
        assert!(!accepts(n) && read_f64(n.as_bytes()).is_none(), "{n}");
    }
    assert!(accepts("1.7976931348623157e308") && accepts("1e308"));
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut rand = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    for _ in 0..20_000 {
        let mut n = String::new();
        if rand(2) == 0 {
            n.push('-');
        }
        let int_len = rand(25) + 1;
        n.push(char::from(b'1' + u8::try_from(rand(9)).unwrap()));
        (1..int_len).for_each(|_| n.push(char::from(b'0' + u8::try_from(rand(10)).unwrap())));
        if rand(2) == 0 {
            n.push('.');
            (0..=rand(25)).for_each(|_| n.push(char::from(b'0' + u8::try_from(rand(10)).unwrap())));
        }
        if rand(3) != 0 {
            write!(n, "e{}", i64::try_from(rand(700)).unwrap() - 350).unwrap();
        }
        number_agrees(&n);
    }
}

/// An object's [`super::Fields`] (indexed up to [`FIELDS`] members, searched in place past it)
/// reads every key as `Val::get` and `serde_json`'s map do: duplicates, escaped keys and `null`.
#[test]
fn fields_agree_with_get_and_serde_json() {
    for members in [0, 1, FIELDS - 1, FIELDS, FIELDS + 1, 40] {
        let mut text = String::from("{");
        for i in 0..members {
            // Every third key is a duplicate of an earlier one; every fifth is written escaped.
            let key = if i % 3 == 2 { format!("k{}", i / 2) } else { format!("k{i}") };
            let key = if i % 5 == 4 { key.replace('k', "\\u006b") } else { key };
            let value = if i % 7 == 6 { "null".to_owned() } else { i.to_string() };
            write!(text, "{}\"{key}\":{value}", if i == 0 { "" } else { "," }).unwrap();
        }
        text.push('}');
        let o = Val::parse(&text).unwrap();
        let f = o.object().unwrap();
        let want: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        for i in 0..=members {
            let key = format!("k{i}");
            let theirs = want.get(&key).filter(|v| !v.is_null()).and_then(Value::as_u64);
            assert_eq!(f.field(&key).and_then(Val::as_u64), theirs, "{members} members, {key}");
            assert_eq!(o.field(&key).and_then(Val::as_u64), theirs, "{members} members, {key}");
            assert_eq!(o.get(&key).is_some(), want.contains_key(&key), "{members} members, {key}");
        }
    }
}

/// `serde_json`'s recursion limit: 127 open containers are fine, 128 are not.
#[test]
fn nesting_stops_where_serde_json_stops() {
    for depth in [1, 126, 127, 128, 129, 400] {
        let arr = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let obj = format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
        assert_eq!(accepts(&arr), serde_accepts(&arr), "arrays {depth}");
        assert_eq!(accepts(&obj), serde_accepts(&obj), "objects {depth}");
    }
    assert!(accepts(&format!("{}{}", "[".repeat(127), "]".repeat(127))));
}

/// A seeded fuzz: valid messages with a byte changed, dropped or doubled still agree with
/// `serde_json` on what is JSON, and on every string, number and member that is read.
#[test]
fn mutated_messages_agree_with_serde_json() {
    if !serde_reads_floats_by_default() {
        return;
    }
    let seeds = [
        r#"{"type":"computer.commands","batch_seq":3,"updates":[{"op":"ready","command_id":"c\u00e9","command":{"type":"computer.move","x":{"absolute":-12.5e1},"y":{"relative":0.25}}}]}"#,
        r#"{"type":"error","error":{"message":"a \"quoted\" \\ line\nnext \ud83d\ude00","code":null},"n":[1,2.5,-3,1e2,18446744073709551615,18446744073709551616]}"#,
        r#"{"type":"memory.update","update":{"update_id":"u","base_revision":7,"upsert_items":[{"id":"s","ciphertext":"A}\"{"}]}}"#,
    ];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut rand = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % n as u64).unwrap()
    };
    let alphabet = b"{}[]\":,\\u0123456789abcdefEe+-. ntrf\t\n";
    let mut checked = 0;
    for _ in 0..20_000 {
        let mut b = seeds[rand(seeds.len())].as_bytes().to_vec();
        for _ in 0..=rand(3) {
            let at = rand(b.len());
            match rand(3) {
                0 => b[at] = alphabet[rand(alphabet.len())],
                1 => drop(b.remove(at)),
                _ => b.insert(at, b[at]),
            }
        }
        let Ok(s) = String::from_utf8(b) else { continue };
        let ours = Val::parse(&s);
        let theirs = serde_json::from_str::<Value>(&s);
        assert_eq!(ours.is_ok(), theirs.is_ok(), "{s}");
        if let (Ok(v), Ok(want)) = (ours, theirs) {
            same(v, &want);
            checked += 1;
        }
    }
    assert!(checked > 1_000, "{checked} valid mutants");
}

/// `v` reads as `want` throughout: kinds, strings, numbers, members and elements.
fn same(v: Val<'_>, want: &Value) {
    match want {
        Value::Null => assert!(v.is_null()),
        Value::Bool(_) => assert!(v.as_str().is_none() && v.as_f64().is_none() && !v.is_null()),
        Value::Number(n) => {
            assert_eq!(v.as_u64(), n.as_u64());
            assert_eq!(v.as_f64().map(f64::to_bits), n.as_f64().map(f64::to_bits));
        }
        Value::String(s) => {
            let j = v.as_str().unwrap();
            assert_eq!(j.chars().collect::<String>(), *s);
            assert!(j.eq_str(s));
        }
        Value::Array(a) => {
            assert_eq!(v.items().count(), a.len());
            for (x, w) in v.items().zip(a) {
                same(x, w);
            }
        }
        Value::Object(m) => {
            for (k, w) in m {
                same(v.get(k).unwrap(), w);
            }
            assert!(v.members().all(|(k, _)| m.contains_key(&k.chars().collect::<String>())));
        }
    }
}

#[test]
fn strings_unescape_once_and_only_when_escaped() {
    let v = Val::parse(r#"["plain", "tab\there \u00e9 \ud83d\ude00 \"q\" \\ \/"]"#).unwrap();
    let mut items = v.items();
    let plain: JStr<'_> = items.next().unwrap().as_str().unwrap();
    let esc = items.next().unwrap().as_str().unwrap();
    assert_eq!(plain.plain(), Some("plain"));
    assert_eq!(esc.plain(), None);
    let mut arena: BumpArena<64> = BumpArena::new();
    let r = esc.alloc(&mut arena).unwrap();
    assert_eq!(core::str::from_utf8(arena.get(r)).unwrap(), "tab\there \u{e9} \u{1F600} \"q\" \\ /");
    // A string that does not fit is `Full`, and nothing is kept.
    let mut tiny: BumpArena<4> = BumpArena::new();
    assert!(esc.alloc(&mut tiny).is_err() && tiny.used() == 0);
    // Ids: at most 64 bytes, unescaped; a type name is cut to 64 bytes.
    let text = format!(r#"["\u0041{}", "\u0041{}"]"#, "b".repeat(63), "b".repeat(64));
    let v = Val::parse(&text).unwrap();
    let mut items = v.items();
    assert_eq!(items.next().unwrap().as_str().unwrap().id().unwrap().as_str(), format!("A{}", "b".repeat(63)));
    let long = items.next().unwrap().as_str().unwrap();
    assert!(long.id().is_err());
    let mut buf = [0u8; 64];
    assert_eq!(long.short(&mut buf), format!("A{}", "b".repeat(63)));
}
