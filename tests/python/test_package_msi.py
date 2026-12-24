"""The Windows installer (`packaging/windows/portos.wxs` and
`scripts/package_msi.py`, release plan §6).

Reads the WiX source as XML and stages from a fake build directory, so it
runs on any host: every File comes from a staged file and every staged
file is installed, ids are unique, the GUIDs are fixed and valid, the
install is per user (no UAC), and the version, icon and manufacturer
reach WiX. Where `wix` is installed it builds the MSI and runs the
Windows Installer validation (ICE) rules on it.

Installing it (I14, test plan §8 Windows checks) runs only where
PORTOS_MSI_INSTALL_TEST=1 and PORTOS_MSI (the release MSI) are set: the
release workflow's Windows runner. It installs silently (`/qn LAUNCH=0`)
for the runner's user and checks the files, the Start-menu shortcut, the
user PATH and start at sign-in; installs the bundled droid plugin into a
test home with `allow_unsigned` turned off, and runs
the installed `portos-tray --check` there, which must report the droid
ready (a fake Codex from the same release build stands in for Codex);
turns start at sign-in off and upgrades, which keeps it off; turns it on
and uninstalls, and checks that everything is gone.
Never set PORTOS_MSI_INSTALL_TEST on a machine whose Port OS you use.
"""

import contextlib
import functools
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
import xml.etree.ElementTree as ET
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_fixture  # noqa: E402
import package_msi  # noqa: E402

NS = {"w": "http://wixtoolset.org/schemas/v4/wxs"}
W = f"{{{NS['w']}}}"
GUID = re.compile(r"[0-9A-F]{8}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{12}")
RUN_KEY = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"
WORKERS = ("portos-computer-use-worker.exe", "portos-rtc-receiver-worker.exe", "portos-skydive-worker.exe", "portos-agent-worker.exe", "portos-avatar.exe")
WIFEDIVE_FILES = [
    "plugins/wifedive/bin/portos-skydive-worker.exe",
    "plugins/wifedive/config.schema.json",
    "plugins/wifedive/plugin.toml",
]


def run(*args):
    out, err = io.StringIO(), io.StringIO()
    release = package_msi.package.codex_release

    def no_fetch(_url, _path):
        raise AssertionError("packaging tests must use an isolated Codex cache with all pinned assets")

    provision = functools.partial(release.provision, download=no_fetch)
    with unittest.mock.patch.object(release, "provision", side_effect=provision):
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = package_msi.main(list(args))
    return code, out.getvalue(), err.getvalue()


def build_upgrade_msi(tmp, *args):
    pin, cache = codex_fixture.fake_release(tmp / "upgrade-codex")
    # The second installer only exercises replacement, so use the fixture and skip compression.
    return run("--profile", "release", "--out", str(tmp / "upgrade"), "--manufacturer", "Test", "--compression", "none",
               *codex_fixture.codex_args(pin, cache), *args)


def fake_agents(into: Path) -> Path:
    """assets/agents with small stand-ins for the models and character packs
    (CI checks out without Git LFS), and a catalog that names them."""
    catalog = json.loads((package_msi.package.AGENTS / "agents.json").read_text(encoding="utf-8"))
    into.mkdir(parents=True)
    for agent in catalog["agents"]:
        if agent.get("model"):
            (into / agent["id"]).mkdir()
            if agent["model"].get("format") == "character":
                assets = []
                for name in ("character.js", "portrait.png", "poster.png"):
                    part = f"{name} stand-in for {agent['id']}".encode()
                    (into / agent["id"] / name).write_bytes(part)
                    assets.append({"path": name, "bytes": len(part), "sha256": hashlib.sha256(part).hexdigest()})
                data = json.dumps({"format": 1, "assets": assets}).encode()
            else:
                data = f"glTF stand-in for {agent['id']}".encode()
            (into / agent["id"] / agent["model"]["file"]).write_bytes(data)
            agent["model"].update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    (into / "agents.json").write_text(json.dumps(catalog), encoding="utf-8")
    shutil.copy(package_msi.package.AGENTS / "NOTICE.md", into / "NOTICE.md")
    return into


def fake_build(build: Path):
    build.mkdir(parents=True)
    for name in ("portos.exe", "wifedive.exe", "portosw.exe", "portos-tray.exe", *WORKERS):
        (build / name).write_bytes(b"MZ " + name.encode())


class WxsTests(unittest.TestCase):
    def setUp(self):
        self.wxs = ET.parse(package_msi.WXS).getroot()
        self.package = self.wxs.find("w:Package", NS)

    def component(self, component_id):
        return next(c for c in self.wxs.iter(f"{W}Component") if c.get("Id") == component_id)

    def test_the_package_is_per_user_with_a_fixed_upgrade_code(self):
        package = self.package
        self.assertEqual(package.get("Scope"), "perUser", "no administrator rights, no UAC prompt")
        self.assertRegex(package.get("UpgradeCode"), GUID)
        self.assertEqual(package.get("UpgradeCode"), "3793FB18-9A39-4646-B791-7D26384BC349", "never change the UpgradeCode")
        self.assertEqual((package.get("Version"), package.get("Manufacturer")), ("$(var.Version)", "$(var.Manufacturer)"))
        self.assertEqual(package.find("w:MajorUpgrade", NS).get("AllowSameVersionUpgrades"), "yes")
        # %LOCALAPPDATA%\Programs\PortOS.
        local = next(d for d in package.findall("w:StandardDirectory", NS) if d.get("Id") == "LocalAppDataFolder")
        programs = local.find("w:Directory", NS)
        self.assertEqual(programs.get("Name"), "Programs")
        self.assertEqual(programs.find("w:Directory", NS).get("Name"), "PortOS")
        self.assertEqual(programs.find("w:Directory", NS).get("Id"), "INSTALLFOLDER")
        # Compressed, in one embedded cabinet; no wizard pages (no UI element).
        self.assertEqual(package.get("Compressed"), "yes")
        self.assertEqual(package.find("w:MediaTemplate", NS).get("EmbedCab"), "yes")
        self.assertEqual([e for e in self.wxs.iter() if e.tag.startswith(W + "UI")], [])
        # Nothing per machine.
        roots = {r.get("Root") for r in self.wxs.iter(f"{W}RegistryValue")} | {r.get("Root") for r in self.wxs.iter(f"{W}RegistrySearch")}
        self.assertEqual(roots, {"HKCU"})

    def test_every_file_is_staged_and_every_staged_file_is_installed(self):
        sources = [f.get("Source") for f in self.wxs.iter(f"{W}File")]
        self.assertTrue(all(s.startswith("$(var.Stage)\\") for s in sources), sources)
        installed = sorted(s[len("$(var.Stage)\\") :].replace("\\", "/") for s in sources)
        self.assertEqual(installed, [p for p, _ in package_msi.contents(Path("build"))])
        # Each File sits in the directory its staged path names.
        parent = {c: p for p in self.wxs.iter() for c in p}
        directories = {d.get("Id"): d for d in self.wxs.iter(f"{W}Directory")}

        def path_of(directory_id):
            """The directory's path below %LOCALAPPDATA%\\Programs\\PortOS."""
            node, names = directories[directory_id], []
            while node.get("Id") != "INSTALLFOLDER":
                names.append(node.get("Name"))
                node = parent[node]
            return "/".join(reversed(names))

        for component in self.wxs.iter(f"{W}Component"):
            file = component.find("w:File", NS)
            if file is None:
                continue
            directory = component.get("Directory") or parent[component].get("Directory")
            staged = file.get("Source")[len("$(var.Stage)\\") :].replace("\\", "/")
            self.assertEqual(path_of(directory), staged.rpartition("/")[0], staged)
            # A per-user component's key path is an HKCU value (ICE38), so
            # its GUID is fixed.
            self.assertIsNone(file.get("KeyPath"), staged)
            key = component.find("w:RegistryValue", NS)
            self.assertEqual((key.get("Root"), key.get("KeyPath")), ("HKCU", "yes"), staged)
            self.assertRegex(component.get("Guid") or "", GUID, staged)
        # Every folder is removed on uninstall (ICE64).
        removed = {r.get("Directory") for r in self.wxs.iter(f"{W}RemoveFolder")}
        self.assertEqual(removed, set(directories))

    def test_the_msi_includes_the_wifedive_release(self):
        groups = {g.get("Id"): g for g in self.wxs.iter(f"{W}ComponentGroup")}
        main_groups = [groups[r.get("Id")] for r in self.package.findall("w:Feature/w:ComponentGroupRef", NS)]
        files = sorted(
            f.get("Source").removeprefix("$(var.Stage)\\").replace("\\", "/")
            for group in main_groups
            for f in group.iter(f"{W}File")
            if "\\plugins\\wifedive\\" in f.get("Source")
        )
        self.assertEqual(files, WIFEDIVE_FILES)

    def test_ids_and_guids_are_unique_and_the_path_is_the_users(self):
        ids = [e.get("Id") for e in self.wxs.iter() if e.get("Id") and not e.tag.endswith("Ref")]
        self.assertEqual(len(ids), len(set(ids)), ids)
        guids = [c.get("Guid") for c in self.wxs.iter(f"{W}Component") if c.get("Guid")]
        self.assertTrue(all(GUID.fullmatch(g) for g in guids), guids)
        self.assertEqual(len(guids), len(set(guids)), guids)
        env = self.component("UserPath").find("w:Environment", NS)
        self.assertEqual(
            {k: env.get(k) for k in ("Name", "Value", "Part", "System", "Permanent")},
            {"Name": "PATH", "Value": "[INSTALLFOLDER]", "Part": "last", "System": "no", "Permanent": "no"},
        )
        referenced = {r.get("Id") for r in self.wxs.iter() if r.tag.endswith(("ComponentRef", "ComponentGroupRef"))}
        defined = {e.get("Id") for e in self.wxs.iter() if e.tag.endswith(("ComponentGroup", "Component")) and e.get("Id")}
        self.assertEqual(referenced, defined)

    def test_the_shortcut_and_start_at_sign_in_run_the_tray(self):
        shortcut = self.component("StartMenuShortcut")
        self.assertEqual(shortcut.get("Directory"), "ProgramMenuFolder")
        link = shortcut.find("w:Shortcut", NS)
        self.assertEqual((link.get("Name"), link.get("Target"), link.get("Icon")), ("Port OS Wifedive", "[#portos_tray.exe]", "PortOS.ico"))
        icon = self.package.find("w:Icon", NS)
        self.assertEqual((icon.get("Id"), icon.get("SourceFile")), ("PortOS.ico", "$(var.Icon)"))
        # Start at sign-in belongs to the tray: no component writes the Run
        # value (an upgrade or a repair would put back one the user turned
        # off, and one the tray wrote would outlive an uninstall).
        run_values = [r for r in self.wxs.iter(f"{W}RegistryValue") if r.get("Key", "").endswith("CurrentVersion\\Run")]
        self.assertEqual(run_values, [])
        actions = {a.get("Id"): a for a in self.package.iter(f"{W}CustomAction")}
        custom = {c.get("Action"): c for c in self.package.iter(f"{W}Custom")}
        for action_id, command in (("StartAtSignInOn", "--start-at-sign-in on"), ("StartAtSignInOff", "--start-at-sign-in off")):
            action = actions[action_id]
            self.assertEqual((action.get("FileRef"), action.get("ExeCommand"), action.get("Return")), ("portos_tray.exe", command, "ignore"))
        # On after a first install only; off on an uninstall, not when an
        # upgrade removes the old version.
        self.assertEqual(custom["StartAtSignInOn"].get("Condition"), 'NOT Installed AND NOT WIX_UPGRADE_DETECTED AND NOT (REMOVE~="ALL")')
        self.assertEqual(custom["StartAtSignInOn"].get("After"), "InstallFinalize")
        self.assertEqual(custom["StartAtSignInOff"].get("Condition"), 'REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE')
        self.assertEqual(custom["StartAtSignInOff"].get("After"), "StopDaemon")

    def test_the_tray_starts_after_a_ui_install_only_and_quits_before_changes(self):
        actions = {a.get("Id"): a for a in self.package.iter(f"{W}CustomAction")}
        custom = {c.get("Action"): c for c in self.package.iter(f"{W}Custom")}
        self.assertEqual(actions["LaunchTray"].get("FileRef"), "portos_tray.exe")
        self.assertEqual(actions["LaunchTray"].get("Return"), "asyncNoWait")
        launch = custom["LaunchTray"].get("Condition")
        self.assertEqual(launch, 'NOT (REMOVE~="ALL") AND ((UILevel > 3 AND NOT (LAUNCH="0")) OR LAUNCH="1")')
        self.assertEqual(custom["LaunchTray"].get("After"), "AnalyticsOff")
        # ANALYTICS=0: the tray's marker, written before the tray starts and pings.
        off = actions["AnalyticsOff"]
        self.assertEqual((off.get("FileRef"), off.get("ExeCommand"), off.get("Return")), ("portos_tray.exe", "--analytics off", "ignore"))
        self.assertEqual(custom["AnalyticsOff"].get("Condition"), 'ANALYTICS="0" AND NOT (REMOVE~="ALL")')
        self.assertEqual(custom["AnalyticsOff"].get("After"), "StartAtSignInOn")
        # Quit the tray and stop the daemon (both may not be running).
        self.assertEqual((actions["QuitTray"].get("ExeCommand"), actions["QuitTray"].get("Return")), ("--quit", "ignore"))
        self.assertEqual((actions["StopDaemon"].get("ExeCommand"), actions["StopDaemon"].get("Return")), ("stop", "ignore"))
        self.assertEqual(custom["QuitTray"].get("Before"), "InstallValidate")
        for action in actions.values():
            self.assertEqual((action.get("Execute"), action.get("Impersonate")), ("immediate", "yes"), action.get("Id"))


class StagerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.build = self.tmp / "target" / "release"
        fake_build(self.build)
        self.agents = fake_agents(self.tmp / "agents")
        # A stand-in for the pinned Codex, already in its cache: nothing is downloaded.
        self.pin, self.cache = codex_fixture.fake_release(self.tmp / "codex")
        self.codex = codex_fixture.codex_args(self.pin, self.cache)

    def test_msi_versions(self):
        self.assertEqual(package_msi.msi_version("1.2.3"), "1.2.3")
        self.assertEqual(package_msi.msi_version("1.2.3-rc.1"), "1.2.3")
        for bad in ("1.2", "v1.2.3", "256.0.0", "1.2.65536", "1.2.3+build"):
            with self.assertRaises(ValueError, msg=bad):
                package_msi.msi_version(bad)

    def test_the_files_are_staged_and_wix_gets_the_variables(self):
        with unittest.mock.patch("urllib.request.urlopen", side_effect=AssertionError("packaging tests must use cached Codex fixtures")):
            self.assertEqual(package_msi.package.provision_codex(package_msi.PLATFORM, self.build, self.cache, self.pin), [])
        staged = package_msi.stage(self.build, self.tmp / "work", self.agents, self.cache, self.pin)
        self.assertEqual(
            sorted(p.relative_to(staged).as_posix() for p in staged.rglob("*") if p.is_file()),
            [p for p, _ in package_msi.contents(self.build)],
        )
        self.assertEqual(
            sorted(p.relative_to(staged).as_posix() for p in (staged / "plugins" / "wifedive").rglob("*") if p.is_file()),
            WIFEDIVE_FILES,
        )
        self.assertFalse((staged / "plugins/wifedive-history.json").exists())
        # The agents' models, beside the tray, with their notices.
        models = sorted(p.relative_to(staged).as_posix() for p in (staged / "agents").rglob("*") if p.is_file())
        claudia = ["agents/claudia/character.js", "agents/claudia/character.json", "agents/claudia/portrait.png", "agents/claudia/poster.png"]
        self.assertEqual(models, ["agents/NOTICE.md", *claudia, "agents/shibu/model.vrm", "agents/shino/model.vrm", "agents/vita/model.vrm"])
        self.assertEqual((staged / "agents" / "vita" / "model.vrm").read_bytes(), (self.agents / "vita" / "model.vrm").read_bytes())
        self.assertEqual((staged / "wifedive.exe").read_bytes(), b"MZ wifedive.exe")
        self.assertTrue((staged / "WIFEDIVE.md").is_file())
        self.assertFalse((staged / "skydive.exe").exists())
        self.assertEqual((staged / "portos.managed").read_bytes(), b"msi\n")
        self.assertEqual((staged / "portosw.exe").read_bytes(), b"MZ portosw.exe")
        self.assertEqual((staged / "portos-tray.exe").read_bytes(), b"MZ portos-tray.exe")
        # The agent's avatar window is installed beside its worker.
        agent = sorted(p.relative_to(staged).as_posix() for p in (staged / "plugins" / "agent").rglob("*") if p.is_file())
        expected = ["bin/codex-code-mode-host.exe", "bin/codex.exe", "bin/portos-agent-worker.exe", "bin/portos-avatar.exe", "config.schema.json"]
        expected += [f"licenses/{name}" for name in ("IPADIC-COPYING", "NOTICE.md", "PHRASE-PINYIN-DATA-LICENSE", "SOURCES", "UNICODE-LICENSE")]
        expected += ["licenses/codex/LICENSE", "licenses/codex/NOTICE", "plugin.toml"]
        self.assertEqual(agent, ["plugins/agent/" + p for p in expected])
        # The pinned Codex, unpacked from its verified archive, beside the worker.
        codex = (staged / "plugins" / "agent" / "bin" / "codex.exe").read_bytes()
        self.assertEqual(codex, codex_fixture.stand_in("codex", package_msi.PLATFORM))
        cmd = package_msi.wix_command(staged, "1.2.3-rc.1", "Example Inc.", Path("o.msi"))
        self.assertEqual(cmd[:4], ["wix", "build", "-arch", "x64"])
        defines = [cmd[i + 1] for i, a in enumerate(cmd) if a == "-d"]
        self.assertEqual(defines, [f"Stage={staged}", f"Icon={package_msi.ICON}", "Version=1.2.3", "Manufacturer=Example Inc.", "Compression=mszip"])
        cmd = package_msi.wix_command(staged, "1.2.3", "Example Inc.", Path("o.msi"), "none")
        self.assertIn("Compression=none", cmd)
        with self.assertRaises(ValueError):
            package_msi.wix_command(staged, "1.2.3", "Example Inc.", Path("o.msi"), "max")
        self.assertTrue(package_msi.ICON.is_file())
        self.assertEqual(cmd[-2:], ["o.msi", str(package_msi.WXS)])
        for bad in ("", " ", "Two\nLines"):
            with self.assertRaises(ValueError):
                package_msi.wix_command(staged, "1.2.3", bad, Path("o.msi"))

    def test_main_needs_a_manufacturer_and_wix_and_the_build(self):
        target = str(self.tmp / "target")
        with unittest.mock.patch.dict("os.environ", {"PORTOS_MSI_MANUFACTURER": ""}):
            code, _, err = run("--target-dir", target, "--manufacturer", "")
        self.assertEqual((code, "--manufacturer" in err), (2, True))
        with unittest.mock.patch("shutil.which", return_value=None):
            code, _, err = run("--target-dir", target, "--manufacturer", "Example Inc.")
        self.assertEqual((code, "WiX toolset" in err), (2, True))
        code, out, err = run("--target-dir", target, "--stage-only", "--agents", str(self.agents), *self.codex)
        self.assertEqual(code, 0, err)
        self.assertEqual(Path(out.strip()), self.tmp / "target" / "msi" / "windows-x64")
        # A Git LFS pointer is not a model.
        model = self.agents / "shino" / "model.vrm"
        model.write_bytes(b"version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n")
        code, _, err = run("--target-dir", target, "--stage-only", "--agents", str(self.agents), *self.codex)
        self.assertEqual((code, "git lfs pull" in err), (1, True), err)
        (self.build / "portos-tray.exe").unlink()
        code, _, err = run("--target-dir", target, "--stage-only", "--agents", str(self.agents), *self.codex)
        self.assertEqual((code, "portos-tray.exe" in err), (1, True))
        # A pin that is not valid packages nothing.
        self.pin.write_text(self.pin.read_text(encoding="utf-8").replace('tag = "', 'tag = "v'), encoding="utf-8")
        code, _, err = run("--target-dir", target, "--stage-only", "--agents", str(self.agents), *self.codex)
        self.assertEqual((code, "invalid codex.release" in err), (1, True), err)

    @unittest.skipUnless(shutil.which("wix"), "the WiX toolset is not installed")
    def test_wix_builds_it(self):
        out = self.tmp / "dist"
        code, stdout, err = run(
            "--target-dir",
            str(self.tmp / "target"),
            "--out",
            str(out),
            "--version",
            "1.2.3",
            "--manufacturer",
            "Example Inc.",
            "--agents",
            str(self.agents),
            *self.codex,
        )
        self.assertEqual(code, 0, err)
        msi = Path(stdout.strip())
        self.assertEqual(msi.name, "portos-wifedive-1.2.3-windows-x64.msi")
        self.assertTrue(msi.read_bytes().startswith(b"\xd0\xcf\x11\xe0"), "an MSI is an OLE compound file")
        self.assertIn(msi.name, (out / "SHA256SUMS").read_text(encoding="utf-8"))
        if os.name == "nt":
            # The Windows Installer rules: errors fail, warnings (ICE91,
            # which every per-user-only package gets) do not.
            result = subprocess.run(["wix", "msi", "validate", str(msi)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_cold_cache_fails_at_the_fetch_boundary(self):
        pin, cache = codex_fixture.fake_release(self.tmp / "cold", cached=False)
        with self.assertRaisesRegex(AssertionError, "isolated Codex cache with all pinned assets"):
            run("--target-dir", str(self.tmp / "target"), "--stage-only", "--agents", str(self.agents), *codex_fixture.codex_args(pin, cache))

    @unittest.skipUnless(os.name == "nt" and shutil.which("wix"), "needs Windows and WiX to inspect the dev installer")
    def test_the_dev_msi_bundles_wifedive_and_defaults_to_unsigned_plugins(self):
        target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
        portos = target / "debug" / "portos.exe"
        if not portos.is_file():
            self.skipTest("run cargo build --workspace first")
        debug = self.build.with_name("debug")
        fake_build(debug)
        shutil.copyfile(portos, debug / "portos.exe")
        code, stdout, err = run(
            "--target-dir", str(debug.parent), "--profile", "debug", "--out", str(self.tmp / "dev"),
            "--manufacturer", "Port OS Development", "--agents", str(self.agents), *self.codex,
        )
        self.assertEqual(code, 0, err)
        msi = Path(stdout.strip())
        extracted = self.tmp / "extracted"
        result = subprocess.run(
            ["wix", "msi", "decompile", "-x", str(extracted), "-o", str(self.tmp / "dev.wxs"), str(msi)],
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        files = {path.name: path for path in extracted.rglob("*") if path.is_file()}
        self.assertTrue({"skydive.plugin.toml", "skydive.config.schema.json", "portos_skydive_worker.exe"} <= files.keys())
        self.assertEqual(files["portos_skydive_worker.exe"].read_bytes(), b"MZ portos-skydive-worker.exe")
        home = self.tmp / "home"
        result = subprocess.run([str(files["portos.exe"]), "--home", str(home), "init"], capture_output=True, timeout=30)
        self.assertEqual(result.returncode, 0, "the packaged CLI must initialize an isolated home")
        self.assertRegex((home / "config" / "portos.toml").read_text(encoding="utf-8"), r"(?m)^allow_unsigned = true$")

    @unittest.skipUnless(shutil.which("wix"), "the WiX toolset is not installed")
    def test_the_upgrade_msi_builds_from_an_isolated_cache(self):
        code, stdout, err = build_upgrade_msi(self.tmp, "--target-dir", str(self.tmp / "target"), "--version", "1.2.3", "--agents", str(self.agents))
        self.assertEqual(code, 0, err)
        self.assertTrue(Path(stdout.strip()).is_file())


def reg_query(key, name):
    """The data of a registry value, or None."""
    result = subprocess.run(["reg", "query", key, "/v", name], capture_output=True, text=True)
    if result.returncode != 0:
        return None
    for line in result.stdout.splitlines():
        parts = line.strip().split(None, 2)
        if len(parts) == 3 and parts[0] == name:
            return parts[2]
    return None


@unittest.skipUnless(
    os.name == "nt" and os.environ.get("PORTOS_MSI_INSTALL_TEST") == "1" and os.environ.get("PORTOS_MSI"),
    "installs Port OS for this user: set PORTOS_MSI_INSTALL_TEST=1 and PORTOS_MSI on a disposable machine (the release workflow's runner)",
)
class InstallTests(unittest.TestCase):
    """Installs the release MSI (PORTOS_MSI) silently for this user, checks
    it and its tray, upgrades it, and uninstalls it.

    The upgrade installs a second MSI built from the same release build
    (`package_msi.py --profile release`, so WiX must be on PATH): a new
    ProductCode at the same version, which the package upgrades in place.
    """

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.local = Path(os.environ["LOCALAPPDATA"])
        self.folder = self.local / "Programs" / "PortOS"
        self.shortcut = Path(os.environ["APPDATA"]) / "Microsoft" / "Windows" / "Start Menu" / "Programs" / "Port OS Wifedive.lnk"
        if (self.local / "PortOS").exists() or self.folder.exists() or reg_query(RUN_KEY, "PortOS") is not None:
            self.skipTest("Port OS is already installed for this user; not touching it")
        self.msi = Path(os.environ["PORTOS_MSI"]).resolve()

    def msiexec(self, name, *args):
        log = self.tmp / f"msiexec-{name}.log"
        result = subprocess.run(["msiexec", *args, "/qn", "/l*v", str(log)], capture_output=True, text=True, timeout=300)
        text = log.read_text(encoding="utf-16", errors="replace") if log.exists() else ""
        return result.returncode, text

    def install(self, name, msi):
        code, log = self.msiexec(name, "/i", str(msi), "LAUNCH=0")
        self.assertEqual(code, 0, log[-4000:])
        return log

    def tray(self, *args, home=None):
        """The installed tray, with its output captured to the end."""
        home_args = ["--home", str(home)] if home else []
        return subprocess.run(
            [str(self.folder / "portos-tray.exe"), *home_args, *args], capture_output=True, text=True, timeout=120, stdin=subprocess.DEVNULL
        )

    def run_value(self):
        return reg_query(RUN_KEY, "PortOS")

    def check_installed(self, codex_runs=True):
        """`codex_runs` is False after the upgrade: its MSI bundles the fake
        Codex from tests/python/codex_fixture.py, which is not a program."""
        names = sorted(p.relative_to(self.folder).as_posix() for p in self.folder.rglob("*") if p.is_file())
        self.assertEqual(names, [p for p, _ in package_msi.contents(Path("build"))])
        self.assertNotIn("skydive.exe", names)
        version = subprocess.check_output([str(self.folder / "wifedive.exe"), "--version"], text=True, timeout=30)
        self.assertRegex(version, r"^wifedive \d+\.")
        # The agents' characters are installed whole, as agents.json (and a
        # pack's character.json) names them.
        self.assertEqual(package_msi.package.agent_problems(self.folder / "agents", package_msi.package.AGENTS / "agents.json"), [])
        # The pinned Codex runs from beside the agent's worker.
        codex = self.folder / "plugins" / "agent" / "bin" / "codex.exe"
        self.assertTrue(codex.is_file(), codex)
        if codex_runs:
            self.check_codex_runs(codex)
        self.assertTrue(self.shortcut.is_file(), self.shortcut)
        self.assertIn(str(self.folder).lower(), (reg_query(r"HKCU\Environment", "Path") or "").lower())

    def check_codex_runs(self, codex):
        version = subprocess.run([str(codex), "--version"], capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
        self.assertEqual(version.stdout.split()[-1:], [package_msi.package.codex_release.pinned()["version"]], version.stdout + version.stderr)

    def portos_json(self, home, *args):
        result = subprocess.run(
            [str(self.folder / "portos.exe"), "--home", str(home), "--json", *args],
            capture_output=True,
            text=True,
            timeout=120,
            stdin=subprocess.DEVNULL,
        )
        self.assertEqual(result.returncode, 0, f"{args}: {result.stdout}{result.stderr}")
        return json.loads(result.stdout)

    def check_the_tray_starts_port_os(self):
        """`portos-tray --check` in a test home with `allow_unsigned` turned
        off: it starts the daemon (with portosw), the bundled droid
        loads, and the tray returns with its output
        captured, though the daemon keeps running. The droid has no window
        and a fake Codex (`portos-fake-codex` from the release build)."""
        home = self.tmp / "home"
        self.addCleanup(self.stop_daemon, home)
        installed = self.portos_json(home, "plugin", "install", "--from", str(self.folder / "plugins" / "agent"))
        self.assertEqual((installed["signature"], installed["trust"]), ("unsigned", "bundled"), installed)
        config = home / "config" / "portos.toml"
        config.write_text(config.read_text(encoding="utf-8").replace("allow_unsigned = true", "allow_unsigned = false"), encoding="utf-8")
        codex = Path(os.environ.get("CARGO_TARGET_DIR", package_msi.REPO / "target")) / "release" / "portos-fake-codex.exe"
        self.assertTrue(codex.is_file(), f"{codex}: build the release workspace first")
        (home / "config" / "instances.d" / "agent.toml").write_text(
            "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\n"
            f"version = {json.dumps(installed['version'])}\n[config]\n"
            'avatar = "none"\nvoice = "off"\nwake_engine = "off"\n'
            f"codex_path = {json.dumps(str(codex))}\nportos_path = {json.dumps(str(self.folder / 'portos.exe'))}\n",
            encoding="utf-8",
        )
        result = self.tray("--check", home=home)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["daemon"], "started", report)
        self.assertEqual(report["droid"]["status"], "ready", report)
        listed = self.portos_json(home, "plugin", "list")["plugins"]
        self.assertEqual([(p["id"], p["trust"]) for p in listed], [("agent", "bundled"), ("wifedive", "bundled")], listed)
        self.assertTrue((home / "logs" / "daemon.log").is_file())
        self.assertEqual(self.status(home), 0, "the daemon runs")
        # The installer stops only the default home's daemon: stop this one
        # before the upgrade replaces its files.
        self.stop_daemon(home)

    def status(self, home):
        portos = self.folder / "portos.exe"
        return subprocess.run([str(portos), "--home", str(home), "--no-ephemeral", "status"], capture_output=True, timeout=60).returncode

    def stop_daemon(self, home):
        portos = self.folder / "portos.exe"
        if not portos.exists():
            return
        subprocess.run([str(portos), "--home", str(home), "stop"], capture_output=True, timeout=60)
        deadline = time.monotonic() + 30
        while self.status(home) != 4:  # 4: no daemon
            self.assertLess(time.monotonic(), deadline, "the daemon did not stop")
            time.sleep(0.2)

    def second_msi(self):
        code, stdout, err = build_upgrade_msi(self.tmp)
        self.assertEqual(code, 0, err)
        return Path(stdout.strip())

    def test_install_upgrade_and_uninstall(self):
        upgrade = self.second_msi()
        log = self.install("install", self.msi)
        self.addCleanup(self.msiexec, "cleanup", "/x", str(upgrade))
        self.addCleanup(self.msiexec, "cleanup-first", "/x", str(self.msi))
        self.check_installed()
        # LAUNCH=0 (and /qn): the tray was not started, but start at sign-in
        # was turned on by it.
        self.assertNotIn("Doing action: LaunchTray", log)
        self.assertEqual((self.run_value() or "").lower(), f'"{self.folder / "portos-tray.exe"}"'.lower())
        self.check_the_tray_starts_port_os()

        # The user turns start at sign-in off; an upgrade (which quits the
        # tray and stops the daemon first) keeps it off.
        self.assertEqual(self.tray("--start-at-sign-in", "off").returncode, 0)
        self.assertIsNone(self.run_value())
        self.install("upgrade", upgrade)
        self.check_installed(codex_runs=False)
        self.assertIsNone(self.run_value(), "the upgrade turned start at sign-in back on")

        # Turned on from the tray again, it is removed by the uninstall.
        self.assertEqual(self.tray("--start-at-sign-in", "on").returncode, 0)
        self.assertIsNotNone(self.run_value())
        code, log = self.msiexec("uninstall", "/x", str(upgrade))
        self.assertEqual(code, 0, log[-4000:])
        self.assertFalse(self.folder.exists(), "the install folder is removed")
        self.assertFalse(self.shortcut.exists())
        self.assertIsNone(self.run_value())
        self.assertNotIn(str(self.folder).lower(), (reg_query(r"HKCU\Environment", "Path") or "").lower())


if __name__ == "__main__":
    unittest.main()
