# What the builder of a droid's own apps is made of

- `codex-app-server`: [Codex](https://github.com/openai/codex) 0.175.0, by OpenAI, unchanged, under the
  [Apache License 2.0](https://github.com/openai/codex/blob/rust-v0.175.0/LICENSE).
- `root/bin/busybox`: [BusyBox](https://busybox.net), Debian's unchanged package `busybox-static` of bookworm, under the
  [GNU General Public License 2](https://busybox.net/license.html). Its source is Debian's
  [source package](https://packages.debian.org/source/bookworm/busybox).
- `root/lib` and `root/lib64`: the GNU C library and GCC's runtime libraries of Debian bookworm, unchanged, under the
  LGPL 2.1 and the GPL 3 with the GCC Runtime Library Exception.
- `root/bin/apptest`: `crates/droid-own` of this repository.
