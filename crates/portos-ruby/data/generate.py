"""Generate echo-ruby's reading tables from the phase 0 sources.

Usage: python3 -I generate.py SOURCE_DIR [OUT_DIR]

SOURCE_DIR holds the upstream files named in SHA256SUMS (next to this script):
Unihan.zip (Unicode 18.0.0), ipadic.tar.gz (mecab-ipadic 2.7.0-20070801) and
ppd-pinyin.txt (phrase-pinyin-data 0.20.1 pinyin.txt). Every source is checked
against its checksum before it is read. OUT_DIR defaults to this directory.

Every table is newline-separated UTF-8, sorted by the bytes of its key (the text
before the first tab), after one header line:
  #echo-ruby <table> 1 <entries> <longest key in characters>

ja.txt     kanji word, tab, the reading of each kanji run separated by spaces.
           Hiragana U+3041..U+3096 is stored one byte each as 0x21..0x76 and
           the prolonged sound mark as 0x7E, so a reading is printable ASCII.
zh-chars   hanzi, tab, customary pinyin (first kMandarin value); then a tab and
           S when the character exists only in Simplified Chinese, or T and its
           Simplified form when it exists only in Traditional (Unihan variants).
zh-phrases Simplified phrase, tab, one pinyin per hanzi separated by spaces (a
           Traditional sentence is looked up through its Simplified forms); only phrases
           whose reading differs from the per-character one, and only those the
           shorter phrases do not already give.
ko-hanja   hanja, tab, its hangul reading (first kHangul value).
"""

import hashlib
import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
IPADIC_ROOT = "mecab-ipadic-2.7.0-20070801/"
# Person and organisation names are never kept.
SKIPPED_FILES = {"Noun.name.csv", "Noun.org.csv"}
# Place names are kept when they are countries or common (MeCab cost below this).
PLACE_MAX_COST = 4000
KANA_BASE = 0x3041
KANA_LAST = 0x3096
CHOON = "ー"


def checked_sources(source_dir):
    sums = {}
    for line in (HERE / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        digest, name = line.split(maxsplit=1)
        sums[name.strip()] = digest
    blobs = {}
    for name, digest in sums.items():
        blob = (Path(source_dir) / name).read_bytes()
        actual = hashlib.sha256(blob).hexdigest()
        if actual != digest:
            raise SystemExit(f"{name}: sha256 {actual} != {digest}")
        blobs[name] = blob
    return blobs


def kanji_like(ch):
    cp = ord(ch)
    return (
        0x3400 <= cp <= 0x4DBF
        or 0x4E00 <= cp <= 0x9FFF
        or 0xF900 <= cp <= 0xFAFF
        or 0x20000 <= cp <= 0x3FFFF
        or ch in "々〆〇ヵヶ"
    )


def kana(ch):
    cp = ord(ch)
    return 0x3041 <= cp <= 0x3096 or 0x30A1 <= cp <= 0x30F6 or ch == CHOON


def hiragana(text):
    out = []
    for ch in text:
        cp = ord(ch)
        out.append(chr(cp - 0x60) if 0x30A1 <= cp <= 0x30F6 else ch)
    return "".join(out)


def runs(surface):
    """Split a surface into (is_kanji, text) runs."""
    parts = []
    for ch in surface:
        flag = kanji_like(ch)
        if parts and parts[-1][0] == flag:
            parts[-1][1] += ch
        else:
            parts.append([flag, ch])
    return parts


def align(surface, reading):
    """The reading of each kanji run, or None when the kana do not line up."""
    pattern = "".join(
        "(.+?)" if is_kanji else re.escape(hiragana(text)) for is_kanji, text in runs(surface)
    )
    match = re.fullmatch(pattern, reading)
    return list(match.groups()) if match else None


def encode_kana(text):
    out = []
    for ch in text:
        cp = ord(ch)
        if KANA_BASE <= cp <= KANA_LAST:
            out.append(chr(0x21 + cp - KANA_BASE))
        elif ch == CHOON:
            out.append("~")
        else:
            return None
    return "".join(out)


def ipadic_rows(blob):
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as archive:
        for member in sorted(archive.getmembers(), key=lambda m: m.name):
            name = member.name.removeprefix(IPADIC_ROOT)
            if "/" in name or not name.endswith(".csv") or name in SKIPPED_FILES:
                continue
            text = archive.extractfile(member).read().decode("euc_jp")
            for line in text.splitlines():
                fields = line.split(",")
                if len(fields) >= 12:
                    yield name, fields


def keep_row(name, fields):
    if name != "Noun.place.csv":
        return True
    return fields[7] == "国" or int(fields[3]) < PLACE_MAX_COST


def japanese(blob):
    best = {}
    for name, fields in ipadic_rows(blob):
        surface, cost, reading = fields[0], int(fields[3]), hiragana(fields[11])
        if not keep_row(name, fields) or not any(kanji_like(ch) for ch in surface):
            continue
        if not all(kanji_like(ch) or kana(ch) for ch in surface):
            continue
        if surface not in best or (cost, reading) < best[surface]:
            best[surface] = (cost, reading)
    table = {}
    for surface, (_, reading) in best.items():
        parts = align(surface, reading)
        if parts is None:
            continue
        encoded = [encode_kana(part) for part in parts]
        if all(encoded):
            table[surface] = encoded
    return {s: r for s, r in table.items() if not redundant_conjugation(s, r, table)}


def redundant_conjugation(surface, readings, table):
    """A form a shorter entry already reads the same: only kana follow it."""
    for end in range(len(surface) - 1, 0, -1):
        if kanji_like(surface[end]):
            return False
        if table.get(surface[:end]) == readings:
            return True
    return False


def unihan_fields(blob, member, wanted):
    with zipfile.ZipFile(io.BytesIO(blob)) as archive:
        text = archive.read(member).decode("utf-8")
    for line in text.splitlines():
        if line.startswith("U+"):
            code, field, value = line.split("\t", 2)
            if field in wanted:
                yield chr(int(code[2:], 16)), field, value.split()


def chinese_chars(blob):
    """Each hanzi's [pinyin, flag]: flag T and the Simplified form when the
    character exists only in Traditional, S when only in Simplified."""
    chars = {}
    for ch, _, values in unihan_fields(blob, "Unihan_Readings.txt", {"kMandarin"}):
        if ord(ch) <= 0xFFFF:
            chars[ch] = [values[0], ""]
    variants = {"kSimplifiedVariant": {}, "kTraditionalVariant": {}}
    wanted = set(variants)
    for ch, field, values in unihan_fields(blob, "Unihan_Variants.txt", wanted):
        variants[field][ch] = [chr(int(v[2:], 16)) for v in values]
    for field, flag in (("kSimplifiedVariant", "T"), ("kTraditionalVariant", "S")):
        for ch, others in variants[field].items():
            if ord(ch) <= 0xFFFF and ch not in others:
                chars.setdefault(ch, ["", ""])
                # A character both ways is ambiguous and stays unflagged.
                chars[ch][1] = "" if chars[ch][1] else flag + (others[0] if flag == "T" else "")
    return chars


def korean_hanja(blob):
    table = {}
    for ch, _, values in unihan_fields(blob, "Unihan_Readings.txt", {"kHangul"}):
        table[ch] = values[0].split(":")[0]
    return table


def greedy(text, phrases, chars, longest):
    out, i = [], 0
    while i < len(text):
        for size in range(min(longest, len(text) - i), 1, -1):
            if text[i : i + size] in phrases:
                out.extend(phrases[text[i : i + size]])
                i += size
                break
        else:
            out.append(chars[text[i]][0])
            i += 1
    return out


def chinese_phrases(blob, chars):
    candidates = {}
    for line in blob.decode("utf-8").splitlines():
        if line.startswith("#") or ": " not in line:
            continue
        phrase, reading = line.split(": ", 1)
        syllables = reading.split()
        if len(syllables) != len(phrase) or not all(ch in chars and chars[ch][0] for ch in phrase):
            continue
        if any(chars[ch][0] != syl for ch, syl in zip(phrase, syllables)):
            candidates[phrase] = syllables
    kept, longest = {}, 2
    for phrase in sorted(candidates, key=lambda p: (len(p), p.encode())):
        if greedy(phrase, kept, chars, longest) != candidates[phrase]:
            kept[phrase] = candidates[phrase]
            longest = max(longest, len(phrase))
    return kept


def write_table(out_dir, name, rows):
    rows = sorted(rows, key=lambda row: row[0].encode("utf-8"))
    longest = max(len(row[0]) for row in rows)
    lines = [f"#echo-ruby {name} 1 {len(rows)} {longest}"]
    lines += ["\t".join(field for field in row if field is not None) for row in rows]
    data = ("\n".join(lines) + "\n").encode("utf-8")
    (Path(out_dir) / f"{name}.txt").write_bytes(data)
    print(f"{name}.txt: {len(rows)} entries, {len(data)} bytes, longest key {longest}")


def main(argv):
    if len(argv) not in (2, 3):
        raise SystemExit(__doc__)
    out_dir = argv[2] if len(argv) == 3 else HERE
    blobs = checked_sources(argv[1])
    ja = japanese(blobs["ipadic.tar.gz"])
    write_table(out_dir, "ja", [(s, " ".join(r)) for s, r in ja.items()])
    chars = chinese_chars(blobs["Unihan.zip"])
    write_table(out_dir, "zh-chars", [(c, r, f or None) for c, (r, f) in chars.items()])
    phrases = chinese_phrases(blobs["ppd-pinyin.txt"], chars)
    write_table(out_dir, "zh-phrases", [(p, " ".join(r)) for p, r in phrases.items()])
    hanja = korean_hanja(blobs["Unihan.zip"])
    write_table(out_dir, "ko-hanja", list(hanja.items()))


if __name__ == "__main__":
    main(sys.argv)
