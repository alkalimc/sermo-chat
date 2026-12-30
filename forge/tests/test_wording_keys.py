"""The wording key list the build measures against must match the sources that read keys."""

from __future__ import annotations

import json
import os
import re
from pathlib import Path

import pytest

from sermo_forge.report.figures import wording_keys

REPO = Path(__file__).resolve().parents[2]
LIST = Path(__file__).resolve().parents[1] / "src" / "sermo_forge" / "wording_keys.txt"


def collect(repo: Path) -> list[str]:
    """UI keys, harness keys, terminal keys and tool-description keys, read from where they are defined."""
    ui = (repo / "frontend/ui/src/i18n/en.ts").read_text(encoding="utf-8")
    keys = set(re.findall(r'^\s+"([A-Za-z0-9_.]+)":', ui, re.M))
    rs = (repo / "engine/crates/prompt/src/text.rs").read_text(encoding="utf-8")
    table = rs.split("const DEFAULTS", 1)[1].split("];", 1)[0]
    keys |= set(re.findall(r'\(\s*"([a-z0-9_.]+)",', table))
    cli = (repo / "engine/crates/sermo-terminal/src/chat/text.rs").read_text(encoding="utf-8")
    table = cli.split("pub const DEFAULTS", 1)[1].split("];", 1)[0]
    keys |= set(re.findall(r'\(\s*"([a-z0-9_.]+)",', table))
    tools = (repo / "engine/crates/api/src/tools.rs").read_text(encoding="utf-8")
    keys |= {f"{ns}.{name}"
             for ns, name in re.findall(r'spec::<\w+>\("(tool(?:\.host)?)", "(\w+)"', tools)}
    snap = json.loads((repo / "engine/crates/api/tests/tools.snapshot.json").read_text(encoding="utf-8"))
    for side, ns in (("shared", "tool"), ("host", "tool.host")):
        for tool in snap[side]["chat"]:
            fn = tool["function"]
            keys |= params(f"{ns}.{fn['name']}", fn["parameters"])
    return sorted(keys)


def params(prefix: str, schema: dict) -> set[str]:
    """`<tool key>.<param>` for every property, and `.<inner>` inside objects and lists of objects."""
    out: set[str] = set()
    for name, prop in schema.get("properties", {}).items():
        out.add(f"{prefix}.{name}")
        out |= params(f"{prefix}.{name}", prop.get("items", prop))
    return out


def test_catalogs_cover_application_and_project_only_content():
    from sermo_forge.host import CONTENT, validate_wording, vocabulary

    crates = REPO / "engine/crates"
    ui = REPO / "frontend/ui/src"
    terminal = crates / "sermo-terminal/src/chat"
    zh = json.loads((ui / "i18n/zh.json").read_text())
    cli = json.loads((terminal / "zh.json").read_text())
    model = json.loads((crates / "prompt/src/zh.json").read_text())
    assert set(collect(REPO)) == zh.keys() | cli.keys() | model.keys()

    contract = json.loads((crates / "api/src/content.json").read_text())
    fields = [k for group in contract.values() for k in group]
    assert len(fields) == len(set(fields))
    assert not any(k.startswith(("cli.", "menu.", "harness.", "tool.", "error.")) for k in fields)
    assert set(wording_keys()) <= set(fields)
    # Project the desktop subset and only shared labels used by the terminal.
    literals = set()
    for path in terminal.rglob("*.rs"):
        if "tests" not in path.parts and path.name != "tests.rs":
            literals.update(re.findall(r'"([\w.]+)"', path.read_text()))
    shared = {key: value for key, value in zh.items()
              if key in literals or key.startswith(("error.", "mode.", "lang.", "action.", "chat."))}
    for path, value in [
        (LIST.with_name("content.json"), contract),
        (ui / "config/content.json", {k: contract[k] for k in ("identity", "localized")}),
        (terminal / "shared.zh.json", shared),
    ]:
        if os.environ.get("UPDATE_SNAPSHOTS"):
            path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        assert json.loads(path.read_text()) == value, "regenerate with UPDATE_SNAPSHOTS=1"
    assert contract == CONTENT
    assert vocabulary({}, {"zh_CN": {"host.name": "馆员"}}) == {"i18n.zh-cn.host.name": "馆员"}
    from sermo_forge import __version__
    from sermo_forge.host import pack_options
    terms = vocabulary({"locale": "zh-CN", "host.address": "读者"},
                       {"zh": {"host.name": "馆员", "person.noun": "成员"},
                        "zh-CN": {"host.name": "管理员"}, "en": {"host.name": "Librarian"}})
    assert terms["i18n.zh-cn.host.name"] == "管理员" and "host.name" not in terms
    assert terms["i18n.zh.person.noun"] == "成员" and "person.noun" not in terms
    variant = vocabulary({}, {"en": {"user.summary.pilot": "I navigate."}}, partial=True)
    with pytest.raises(ValueError, match="Undeclared player identity"):
        pack_options({"wording": variant})
    assert pack_options({"wording": {"user.summary.pilot": "我负责领航。", **variant}})["wording"] == {
        "user.summary.pilot": "我负责领航。", **variant}
    with pytest.raises(ValueError, match="Undeclared player identity"):
        vocabulary({"user.label.pilot": "Pilot"})
    pilot = {"user.summary.pilot": "负责航线规划。", "user.label.pilot": "领航员"}
    assert vocabulary(pilot, {"en": {"user.label.pilot": "Pilot"}})["i18n.en.user.label.pilot"] == "Pilot"
    assert vocabulary(terms) == terms
    assert pack_options({"wording": terms})["version"] == __version__
    assert pack_options({"version": "2.0.0"}) == {"version": "2.0.0"}
    for key in ["menu.app", "i18n.en.menu.app", "harness.rules", "cli.help", "tool.search",
                "i18n.zh.host.manner", "i18n..host.name", "user.title", "clock.in_world"]:
        with pytest.raises(ValueError):
            validate_wording({key: "invalid"})


def test_missing_figure_counts_unworded_keys():
    from types import SimpleNamespace

    from sermo_forge.report.figures import _d_wording_missing

    keys = wording_keys()
    value, _shown = _d_wording_missing(SimpleNamespace(pack=SimpleNamespace(wording={})), None)
    assert value == len(keys)
    full = dict.fromkeys(keys, "x")
    full["locale"] = "en"
    assert _d_wording_missing(SimpleNamespace(pack=SimpleNamespace(wording=full)), None)[0] == 0
