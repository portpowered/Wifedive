# Reading dictionaries: notices

The droid's subtitles show readings over Chinese, Japanese and Korean text
(furigana, pinyin, romanization). The code that finds them, `crates/portos-ruby`,
is vendored from portos-echo's `echo-ruby` crate
(<https://github.com/portpowered/portos-echo>, `crates/echo-ruby` at commit
`75acad246a16511371a2634da5922cac49603679`, Apache-2.0; Port OS is MIT or
Apache-2.0). Its reading tables (`crates/portos-ruby/data/`) are byte for byte
the same as portos-echo's and are compiled into `portos-agent-worker`.

The tables are derived from:

- mecab-ipadic 2.7.0-20070801. Copyright 2000-2003 Nara Institute of Science
  and Technology; ICOT Free Software provisions. Licence: `IPADIC-COPYING`,
  which must accompany every copy, original or modified.
- The Unicode Han Database (Unihan) 18.0.0. Copyright 1991-2026 Unicode, Inc.
  Licence: `UNICODE-LICENSE` (Unicode License v3, SPDX Unicode-3.0).
- phrase-pinyin-data 0.20.1. Copyright 2017 mozillazg. Licence:
  `PHRASE-PINYIN-DATA-LICENSE` (MIT).

`SOURCES` says which table comes from which file. The licence texts are in
this directory, which the release archives and installers ship beside the
agent plugin as `plugins/agent/licenses/`.
