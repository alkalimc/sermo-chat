"""`forge persona`: endpoints file, keychain, wire APIs, material, gates, resume, probe.

Offline throughout: replies are recorded fixtures served by an `httpx.MockTransport`,
the key lookup is injected, and the real `keyring` and sockets are patched to raise.
"""

from __future__ import annotations

import json
import re
from dataclasses import replace
from pathlib import Path

import httpx
import pytest
from persona_support import (
    ENDPOINTS,
    KEY,
    PLACEHOLDER,
    FakeEndpoint,
    build_folio,
    key_lookup,
    offline,  # noqa: F401  (autouse fixture)
    output_of,
    recorded,
)

from sermo_forge.config import Paths
from sermo_forge.persona import generator as generator_mod
from sermo_forge.persona.client import CallError, Client, parse_output
from sermo_forge.persona.command import UsageError, execute
from sermo_forge.persona.endpoints import (
    Endpoints,
    EndpointsError,
    default_path,
    persona_target,
)
from sermo_forge.persona.gates import META, PRESCRIPTIVE, STRUCTURE, Lexicons, check
from sermo_forge.persona.generator import DEFAULT, Correction, Generator, HostSource
from sermo_forge.persona import stale as stale_mod
from sermo_forge.persona.material import (
    Example,
    estimate_tokens,
    for_host,
    for_person,
    select_examples,
    speech_units,
)
from sermo_forge.persona.params import Persona
from sermo_forge.persona.store import RawCache
from sermo_forge.persona.run import (
    ERROR,
    FAILED,
    RESTORED,
    RESUMED,
    SKIPPED,
    WRITTEN,
    ineligible,
    probe_set,
)

GEN = replace(
    DEFAULT,
    label="test",
    host_system=generator_mod._DEFAULT_HOST_SYSTEM,
    host=HostSource(names=("Signal",), titles=("Signal",)),
    title_kinds=(("dossier", r"Quote: .*", "quote"), ("dossier", r"Token description", "drop")),
    user_name_patterns=(r"\bDr\.\s?(?!<reader>)[A-Z][a-z]+",),
)


@pytest.fixture
def paths(tmp_path: Path) -> Paths:
    p = Paths.for_pack("toy", home=tmp_path / "home").ensure()
    build_folio(p.folio)
    return p


@pytest.fixture
def endpoints_file(tmp_path: Path):
    def write(wire: str = "responses") -> Path:
        path = tmp_path / f"endpoints-{wire}.toml"
        path.write_text(ENDPOINTS.format(wire=wire), encoding="utf-8")
        return path
    return write


@pytest.fixture
def toy():
    from sermo_forge.pack import load_pack
    return load_pack("toy")


def run(toy, paths, endpoints_file, endpoint: FakeEndpoint, *, wire: str = "responses",
        gen: Generator = GEN, **kw):
    kw.setdefault("lookup", key_lookup())
    return execute(toy, paths, endpoints_path=endpoints_file(wire), transport=endpoint.transport,
                   counter=estimate_tokens, generator=gen,
                   params_path=paths.home / "none.toml", **kw)


def rows(paths: Paths) -> dict[tuple[str, str], tuple[str, str]]:
    import sqlite3
    db = sqlite3.connect(paths.folio)
    try:
        return {(s, sl): (b, v) for s, sl, b, v in db.execute(
            "SELECT subject, slot, body, generator_version FROM prompts")}
    finally:
        db.close()


# --------------------------------------------------------------------------- #
# endpoints file and keychain
# --------------------------------------------------------------------------- #


def test_endpoints_mirror_the_engine_shape():
    e = Endpoints.from_toml(ENDPOINTS.format(wire="responses"))
    assert e.profiles[0].wire_api == "responses"
    assert e.profiles[0].models[0].forced_tool is True
    assert e.roles.persona.reasoning == "high" and e.roles.chat.reasoning is None
    assert Endpoints.from_toml("") == Endpoints()


def test_endpoints_accept_an_optional_host_role():
    text = ("[[profile]]\nname='a'\nbase_url='https://example.invalid'\nwire_api='chat'\n[roles]\n"
            "chat={profile='a', model='m'}\nhost={profile='a', model='h'}\n")
    assert Endpoints.from_toml(text).roles.host.model == "h"
    with pytest.raises(EndpointsError, match="not defined"):
        Endpoints.from_toml(text.replace("host={profile='a'", "host={profile='b'"))


@pytest.mark.parametrize("text, message", [
    ("[[profile]]\nname='a'\nbase_url='https://example.invalid'\nwire_api='chat'\napi_key='k'\n", "unknown key"),
    ("[[profile]]\nname='a'\nbase_url='https://example.invalid'\nwire_api='grpc'\n", "wire_api"),
    ("[[profile]]\nname='a'\nbase_url='https://example.invalid'\nwire_api='chat'\n" * 2, "twice"),
    ("[roles]\nchat = { profile = 'nope', model = 'm' }\n", "not defined"),
    ("[[profile]]\nname='a'\nbase_url='https://example.invalid'\nwire_api='chat'\n[[profile.model]]\nid='m'\n"
     "context_window='big'\n", "wrong type"),
])
def test_endpoints_reject_what_the_engine_rejects(text, message):
    with pytest.raises(EndpointsError, match=message):
        Endpoints.from_toml(text)


def test_endpoints_path_follows_sermo_home(monkeypatch, tmp_path):
    monkeypatch.setenv("SERMO_HOME", str(tmp_path))
    assert default_path() == tmp_path / "settings.toml"
    with pytest.raises(EndpointsError) as exc:
        Endpoints.load()
    assert "--endpoints" in exc.value.hint


def test_key_comes_from_the_keychain_account_only(monkeypatch):
    monkeypatch.setenv("OPENAI_API_KEY", "from-env")  # must be ignored
    e = Endpoints.from_toml(ENDPOINTS.format(wire="responses"))
    lookup = key_lookup()
    target = persona_target(e, lookup)
    assert target.endpoint == e.profiles[0].bind(target.role.model, KEY)
    assert lookup.seen == [("sermo", "profile.primary")]
    assert KEY not in repr(target)


@pytest.mark.parametrize(("label", "protocol"), [
    ("/v1/chat/completions", "chat"), ("/v1/responses", "responses"), ("anthropic", "messages"),
])
def test_canonical_interfaces_use_the_sermo_keychain_service(label, protocol):
    e = Endpoints.from_toml(ENDPOINTS.format(wire=label))
    target = persona_target(e, lambda service, _account: KEY if service == "sermo" else None)
    assert e.profiles[0].wire_api == protocol
    assert target.endpoint == e.profiles[0].bind(target.role.model, KEY)


def test_missing_key_names_the_fix():
    e = Endpoints.from_toml(ENDPOINTS.format(wire="responses"))
    with pytest.raises(EndpointsError) as exc:
        persona_target(e, key_lookup(None))
    assert exc.value.hint.endswith(
        "security add-generic-password -s sermo -a profile.primary -w")


def test_missing_persona_role_is_a_usage_error(toy, paths, tmp_path):
    path = tmp_path / "e.toml"
    path.write_text(ENDPOINTS.format(wire="chat").replace('persona = {', '# persona = {'))
    with pytest.raises(UsageError, match="no `persona` role"):
        execute(toy, paths, endpoints_path=path, lookup=key_lookup())


# --------------------------------------------------------------------------- #
# client: both wire APIs
# --------------------------------------------------------------------------- #


def client(endpoint: FakeEndpoint, wire: str, retries: int = 3) -> Client:
    target = persona_target(Endpoints.from_toml(ENDPOINTS.format(wire=wire)), key_lookup())
    return Client(target, retries=retries, transport=endpoint.transport, wait=lambda _s: 0)


def test_responses_request_shape_and_usage():
    ep = FakeEndpoint(recorded("responses_ok.json"))
    with client(ep, "responses") as c:
        reply = c.call("sys", "user", GEN.schema(False))
    req = ep.requests[0]
    assert req.url == "https://llm.example.invalid/v1/responses"
    assert req.headers["authorization"] == f"Bearer {KEY}"
    body = ep.bodies[0]
    assert body["store"] is False and body["reasoning"] == {"effort": "high"}
    assert body["input"][0] == {"role": "system", "content": "sys"}
    fmt = body["text"]["format"]
    assert fmt["type"] == "json_schema" and fmt["strict"] is True
    assert fmt["schema"]["required"] == list(generator_mod.PERSON_FIELDS)
    assert reply.output == output_of("responses_ok.json")
    assert reply.usage.as_dict() == {"input": 1200, "cached": 0, "output": 310, "reasoning": 180}


def test_chat_request_shape_and_usage():
    ep = FakeEndpoint(recorded("chat_ok.json"))
    with client(ep, "chat") as c:
        reply = c.call("sys", "user", GEN.schema(True))
    assert ep.requests[0].url == "https://llm.example.invalid/v1/chat/completions"
    body = ep.bodies[0]
    assert body["reasoning_effort"] == "high" and "store" not in body
    assert body["response_format"]["json_schema"]["schema"]["required"][-2:] == ["in_world", "meta"]
    assert reply.usage.cached == 128 and reply.usage.output == 250


def test_fenced_output_is_accepted():
    assert parse_output(recorded("chat_fenced.json")["choices"][0]["message"]["content"]) \
        == output_of("chat_ok.json")


def test_transient_failures_retry_and_are_billed():
    ep = FakeEndpoint((503, {"error": {"message": "busy"}}), recorded("responses_incomplete.json"),
                      recorded("responses_ok.json"))
    with client(ep, "responses") as c:
        reply = c.call("s", "u", GEN.schema(False))
    assert reply.attempts == 3 and len(ep.requests) == 3
    assert reply.wasted.input == 1200  # the incomplete reply was billed


def test_retries_are_bounded():
    ep = FakeEndpoint((503, {"error": {"message": "slow down"}}))
    with client(ep, "chat", retries=2) as c:
        for _ in range(2):
            with pytest.raises(CallError, match="2 attempt"):
                c.call("s", "u", GEN.schema(False))
        with pytest.raises(CallError, match="requests suspended"):
            c.call("s", "u", GEN.schema(False))
    assert len(ep.requests) == 4


def test_client_errors_are_final():
    ep = FakeEndpoint((401, {"error": {"message": "bad key"}}))
    with client(ep, "responses") as c:
        with pytest.raises(CallError, match="401: bad key"):
            c.call("s", "u", GEN.schema(False))
        with pytest.raises(CallError, match="requests suspended"):
            c.call("s", "u", GEN.schema(False))
    assert len(ep.requests) == 1


def test_usage_reads_both_shapes():
    with client(FakeEndpoint(recorded("chat_ok.json")), "chat") as c:
        assert c.call("s", "u", GEN.schema(False)).usage.input == 900
    body = {**recorded("responses_ok.json"), "usage": {}}
    with client(FakeEndpoint(body), "responses") as c:
        usage = c.call("s", "u", GEN.schema(False)).usage
    assert usage.as_dict() == {"input": 0, "cached": 0, "output": 0, "reasoning": 0}


# --------------------------------------------------------------------------- #
# material
# --------------------------------------------------------------------------- #


def open_db(paths: Paths):
    import sqlite3
    return sqlite3.connect(paths.folio)


def test_material_is_the_union_over_forms_tagged_by_form(paths):
    db = open_db(paths)
    mat = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ")
    kinds = {(i.kind, i.form_page) for i in mat.items}
    assert ("voice", "Alice (Winter)") in kinds and ("voice", "Alice") in kinds
    assert ("quote", "Alice") in kinds and ("char_ref", "Alice") in kinds
    assert all("brass button" not in i.text for i in mat.items)  # dropped by title
    story = [(s.form_page, s.text) for s in mat.story]
    assert ("Alice (Winter)", "Snow on the lens again.") in story
    assert ("Alice", f"Good morning, Dr.{PLACEHOLDER}.") in story
    assert all("boats" not in t for _f, t in story)  # other speakers are not her lines
    text = mat.render(GEN, ": ")
    assert "[Alice (Winter)] Greeting: Cold tonight." in text
    assert PLACEHOLDER in text  # kept verbatim for runtime substitution
    assert text.index("## Identity card") < text.index("## Voice lines")


def test_story_lines_carry_what_they_answer(paths, tmp_path):
    db = open_db(paths)
    mat = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ")
    before = {s.text: s.before for s in mat.story}
    assert before["Good morning, Dr.<reader>."] == "The harbour is quiet."
    assert before["Then we wait."] == "Bob: The boats are late again."
    assert before["Snow on the lens again."] == ""  # first line of its unit
    text = mat.render(GEN, ": ")
    assert "  Bob: The boats are late again.\n[Alice] Then we wait." in text
    line = next(s for s in mat.story if s.text == "Then we wait.")
    assert line.tokens == estimate_tokens(line.before + line.text)  # context is billed

    db.execute("UPDATE chunks SET span_of='local' WHERE text LIKE '%boats are late%'")
    db.execute("INSERT OR REPLACE INTO manifest(key,value) VALUES(?,?)",
               ("scoped_speakers", json.dumps({"local": {"Bob": "Alice", "Alice": None}})))
    story = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ").story
    assert "The boats are late again." in {s.text for s in story}
    assert "Then we wait." not in {s.text for s in story}
    db.execute("UPDATE manifest SET value=? WHERE key='scoped_speakers'",
               (json.dumps({"local": {"Bob": "Alice", "Alice": "Alice"}}),))
    story = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ").story
    assert next(s.form_page for s in story if s.text == "The boats are late again.") == "Bob"
    assert next(s.form_page for s in story if s.text == "Then we wait.") == "Alice"
    borrowed = replace(GEN, excluded_speakers={"local": ("Bob",)})
    filtered = for_person(db, "Alice", borrowed, Persona(), estimate_tokens, ": ")
    assert not any("boats are late" in s.text for s in filtered.story)
    assert any("boats are late" in s.before for s in filtered.story)
    solo = replace(filtered, members=())
    one = replace(solo, single_context_source=True)
    for old, new in [(solo, filtered), (filtered, solo), (one, solo), (solo, one)]:
        diff = stale_mod.compare(stale_mod.source_of(old), new)
        assert diff.changed == diff.sent > 0 and not diff.new
    cache = RawCache(tmp_path / "mixed")
    current = stale_mod.current_material(db, borrowed, ": ")
    cache.save("Alice", "v1", {}, {}, {}, stale_mod.source_of(for_person(
        db, "Alice", GEN, Persona(), estimate_tokens, ": ")))
    assert stale_mod.check(db, cache, "v1", ["Alice"], current).stale[0].changed == 1
    cache.save("Alice", "v1", {}, {}, {}, stale_mod.source_of(filtered))
    assert stale_mod.check(db, cache, "v1", ["Alice"], current).current == 1


def test_line_drops_remove_matching_lines_only(paths):
    db = open_db(paths)
    gen = replace(GEN, line_drops=(r"home: .*",))
    card = next(i for i in for_person(db, "Alice", gen, Persona(), estimate_tokens, ": ").items
                if i.kind == "card")
    assert card.text == "role: Keeper of the northern light"
    assert gen.version(model="m", reasoning=None, params=Persona()) != GEN.version(
        model="m", reasoning=None, params=Persona())


def test_material_budget_drops_and_counts(paths):
    db = open_db(paths)
    tight = Persona(material_tokens=30, story_tokens=8)
    mat = for_person(db, "Alice", GEN, tight, estimate_tokens, ": ")
    assert mat.tokens == estimate_tokens(mat.render(GEN, ": ")) <= 30
    assert tight.for_speech(1).tone_rules == (1, 1)
    assert tight.for_speech(4) is tight
    from sermo_forge.persona.evidence import Line, Material
    scene = Material("Alice", "Alice", [], story=[Line("Alice", "Tea", t, 1) for t in "abc"])
    assert tight.for_speech(scene.speech_count, contexts=scene.speech_contexts).tone_rules == (1, 3)
    literal = "{user_placeholder} / {prompt_chars}"
    assert generator_mod.fill("{material}", {"material": literal, "prompt_chars": 10}) == literal
    assert mat.dropped and mat.story_found == 3 and len(mat.story) < 3


def test_budget_fills_identity_and_voice_before_dossier_and_keeps_what_fits(paths):
    db = open_db(paths)
    full = for_person(db, "Alice", GEN, Persona(material_tokens=10**6, story_tokens=0),
                      estimate_tokens, ": ")
    own = sum(i.tokens for i in full.items if i.kind in ("card", "voice"))
    assert own < full.tokens
    mat = for_person(db, "Alice", GEN, Persona(material_tokens=own, story_tokens=0),
                     estimate_tokens, ": ")
    assert {i.kind for i in mat.items} == {"card", "voice"}
    assert mat.dropped.get("quote") and mat.dropped.get("char_ref") and not mat.story


def test_story_budget_is_reserved_before_the_items(paths):
    db = open_db(paths)
    p = Persona(material_tokens=60, story_tokens=27)
    mat = for_person(db, "Alice", GEN, p, estimate_tokens, ": ")
    assert mat.story and sum(s.tokens for s in mat.story) <= 27 and mat.tokens <= 60
    from sermo_forge.persona.evidence import Line, Material
    from sermo_forge.persona.sampling import budget

    candidates = [Line("A", title, "x", 1) for title in ("Short", "long" * 100)]
    for cap in (1, 70):
        mat = Material("A", "A", ["A"])
        budget(mat, [], candidates, Persona(material_tokens=500, story_tokens=cap), GEN, len, ": ")
        assert len(mat.render(GEN, ": ")) <= cap
        assert mat.story == (candidates[:1] if cap > 1 else [])

    # Reserved exchanges must be contiguous in the original unit. A skipped
    # response cannot turn two fragments into one apparent conversation.
    from sermo_forge.persona.sampling import _sample

    lines = [Line("A", "dock", str(i), 1, "B: Ready?", "u", position=i)
             for i in (2, 6, 8, 11, 15, 19, 23, 29, 33, 35, 39, 45)]
    assert set(lines[1:3]) <= set(_sample(lines, 8, ": "))
    mat = Material("A", "A", ["A"], story=lines[:3])
    assert "[A] 2\n\n  B" in mat.render(GEN, ": ")
    assert "[A] 6\n  B" in mat.render(GEN, ": ")

    from sermo_forge.persona.evidence import Item

    managed = replace(GEN, identity_fields=("place",))
    mat = Material("A", "A", ["A"])
    # An uncuttable dossier must release its reservation to actual dialogue.
    items = [Item("dossier", "A", "", "d" * 500, 500)]
    budget(mat, items, lines, Persona(material_tokens=198, story_tokens=198), managed, len, ": ")
    assert 160 <= mat.tokens == len(mat.render(managed, ": ")) <= 198
    assert mat.dropped == {"dossier": 1, "story": len(lines) - len(mat.story)}


def test_thin_people_send_everything_under_the_default_budget(paths):
    db = open_db(paths)
    for person in ("Bob", "Carol", "Frank", "Gil", "Alice"):
        mat = for_person(db, person, GEN, Persona(), estimate_tokens, ": ")
        assert not mat.dropped, person
    assert Persona().material_tokens == 5000 and Persona().story_tokens == 1500


def test_material_names_the_units_it_was_made_from(paths):
    db = open_db(paths)
    p = Persona(material_tokens=40, story_tokens=0)
    mat = for_person(db, "Alice", GEN, p, estimate_tokens, ": ")
    assert mat.sent and mat.sent < mat.attributed  # something was left out for budget
    assert "voice:0004" in mat.attributed and "profile:0003" not in mat.attributed  # dropped
    everything = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ")
    assert {"dialogue:0007", "dialogue:0008"} <= everything.sent
    assert "dialogue:0007" in everything.attributed


def test_host_material_is_found_by_name(paths):
    db = open_db(paths)
    mat = for_host(db, GEN.host, GEN, Persona(), estimate_tokens, ": ")
    assert [s.text for s in mat.story] == [
        f"Welcome back, {PLACEHOLDER}. Two messages are waiting.", "One, from the ferry office."]
    assert [i.kind for i in mat.items] == ["lore"]
    assert {s.form_page for s in mat.story} == {"Signal"}
    assert mat.story[1].before == "Carol: Anything for me?"


def test_estimate_counts_wide_characters_one_each():
    assert estimate_tokens("abcdefgh") == 2
    assert estimate_tokens("\u4e00\u4e8c\u4e09") == 3  # three wide characters
    assert estimate_tokens("") == 0


def test_probe_set_is_thickest_three_then_thinnest_two_eligible(paths):
    # Erin has the lowest confidence but only a card: the thin end skips her.
    assert probe_set(open_db(paths), Persona()) == ["Alice", "Bob", "Carol", "Frank", "Gil"]
    # With the rule off she is back, and Dan (no material at all) still is not.
    assert probe_set(open_db(paths), Persona(min_own_units=0)) == [
        "Alice", "Bob", "Carol", "Erin", "Frank"]


def test_eligibility_counts_voice_and_dialogue_units_by_shape(paths):
    db = open_db(paths)
    assert speech_units(db) == {"Alice": 4, "Bob": 3, "Carol": 1, "Frank": 1, "Gil": 1}
    skip = ineligible(db, Persona())
    assert sorted(skip) == ["Dan", "Erin"]
    assert "0 voice or dialogue unit(s)" in skip["Erin"] and "min_own_units 1" in skip["Erin"]
    # A stricter floor, and templates found by declared shape, not by name.
    assert sorted(ineligible(db, Persona(min_own_units=2))) == [
        "Carol", "Dan", "Erin", "Frank", "Gil"]
    db.execute("UPDATE manifest SET value=? WHERE key='template_shapes'",
               (json.dumps({"profile": "profile", "voice": "lore", "dialogue": "dialogue"}),))
    assert speech_units(db) == {"Alice": 2, "Bob": 2, "Carol": 1}


# --------------------------------------------------------------------------- #
# gates
# --------------------------------------------------------------------------- #


def judge(output: dict, host: bool = False):
    return check(output, host=host, gen=GEN, lex=Lexicons(GEN, PLACEHOLDER), p=Persona(),
                 count=estimate_tokens)


def test_good_output_passes():
    v = judge(output_of("responses_ok.json"))
    assert v.passed, v.reasons()
    assert v.tokens["system_prompt"] > 0


def test_prescriptive_phrasing_fails_gate_six():
    v = judge(output_of("responses_prescriptive.json"))
    assert v.count(PRESCRIPTIVE) == 3 and v.count(META) == 0
    assert all(f.slot == "system_prompt" for f in v.findings)


def test_quoted_examples_are_not_prescriptive_but_can_still_leak():
    base = output_of("responses_ok.json")
    quoted = {**base, "tone_rules": [*base["tone_rules"],
                                     'Cuts a topic off: "Never bring that up again."']}
    assert judge(quoted).passed
    bare = {**base, "tone_rules": [*base["tone_rules"], "Never bring up the war."]}
    assert judge(bare).count(PRESCRIPTIVE) == 1
    leak = {**base, "tone_rules": [*base["tone_rules"], 'Says "this game is rigged".']}
    assert judge(leak).count(META) == 1


def test_meta_leak_fails_gate_two():
    v = judge(output_of("responses_meta_leak.json"))
    assert v.count(META) == 1 and v.findings[0].slot == "tone_rules"


def test_host_meta_layer_may_use_meta_words_but_nothing_else_may():
    out = output_of("responses_host.json")
    assert judge(out, host=True).passed
    leaky = dict(out, in_world=out["in_world"] + " It runs on an endpoint.")
    v = judge(leaky, host=True)
    assert [(f.gate, f.slot) for f in v.findings] == [(META, "in_world")]


def test_ascii_meta_terms_match_whole_words_only():
    out = dict(output_of("responses_ok.json"), capability_line="Rapid tides; gamekeeper")
    assert judge(out).passed


@pytest.mark.parametrize("change, detail", [
    ({"tone_rules": ["one", "two"]}, "outside persona.tone_rules"),
    ({"capability_line": "x" * 41}, "persona.capability_chars"),
    ({"capability_line": "  "}, "missing, empty"),
    ({"system_prompt": "word " * 3000}, "persona.prompt_tokens"),
    ({"extra": "field"}, "unexpected field"),
])
def test_structure_and_budget_gate_five(change, detail):
    v = judge({**output_of("responses_ok.json"), **change})
    assert v.count(STRUCTURE) >= 1 and any(detail in r for r in v.reasons())


def test_missing_host_layers_fail_gate_five():
    v = judge(output_of("responses_ok.json"), host=True)
    assert {f.slot for f in v.findings} == {"in_world", "meta"}


@pytest.mark.parametrize("text", [
    "Good morning, Dr.Harbour.",       # an invented name
    "Good morning, <Reader>.",         # an altered placeholder
    "Good morning, reader.",           # the placeholder's word without its brackets
])
def test_user_is_named_only_by_the_placeholder(text):
    v = judge({**output_of("responses_ok.json"), "capability_line": text})
    assert v.count(STRUCTURE) == 1 and "names the user" in v.reasons()[0]


def test_placeholder_itself_passes():
    out = {**output_of("responses_ok.json"), "capability_line": f"Ask Dr.{PLACEHOLDER}."}
    assert judge(out).passed


# --------------------------------------------------------------------------- #
# whole runs
# --------------------------------------------------------------------------- #


def test_designed_assistant_uses_the_same_run_and_keeps_last_good_layers(toy, paths, endpoints_file):
    pack = replace(toy, synthesize_host=True,
                   wording={"host.name": "Guide", "host.role": "Harbor archivist"})
    gen = replace(generator_mod.load(pack), identity_fields=("home",))
    assert gen.host and not gen.host.names
    assert gen.fields(True) == ("in_world", "meta")

    def reply(body):
        output = ({"in_world": "Attentive", "meta": "Precise"}
                  if "Harbor archivist" in body["input"][1]["content"] else
                  {"system_prompt": "You speak plainly.", "tone_rules": ["a", "b", "c"]})
        assert set(body["text"]["format"]["schema"]["properties"]) == set(output)
        raw = recorded("responses_host.json")
        msg = next(i for i in raw["output"] if i["type"] == "message")
        msg["content"][0]["text"] = json.dumps(output)
        return raw

    endpoint = FakeEndpoint(reply)
    report = run(pack, paths, endpoints_file, endpoint, gen=gen).report
    assert report.outcomes[-1].subject == "host" and report.outcomes[-1].status == WRITTEN
    assert report.outcomes[0].status == WRITTEN
    before = rows(paths)
    assert before["host", "in_world"] == ("Attentive", report.host_version)
    assert before["host", "meta"] == ("Precise", report.host_version)
    assert report.host_version != report.version and ("host", "system") not in before
    again = run(pack, paths, endpoints_file, FakeEndpoint(), only=["host"], gen=gen,
                lookup=key_lookup(None))
    assert again.report.outcomes[0].status == RESUMED
    # Changes to roster instructions leave the assistant reusable and vice versa.
    edited = replace(gen, system=gen.system + " Alternate phrasing.")
    same = run(pack, paths, endpoints_file, FakeEndpoint(), only=["host"], gen=edited,
               lookup=key_lookup(None)).report
    assert same.version != report.version and same.host_version == report.host_version
    assert before["Alice", "capability"][0] and before["Alice", "lines"][0]
    cache = RawCache(paths.pack_dir / "persona/raw")
    assert set(cache.load("Alice", report.version)) == {"system_prompt", "tone_rules"}
    with open_db(paths) as db:
        db.execute("UPDATE prompts SET body='Wrong' WHERE subject='Alice' AND slot IN ('capability','lines')")
        # A crash after replacing the same-version cache can leave *valid*
        # older text in the database. Restoring must still prefer the cache.
        db.execute("UPDATE prompts SET body='Earlier voice.' WHERE subject='Alice' AND slot='system'")
    local = run(pack, paths, endpoints_file, FakeEndpoint(), only=["Alice"], gen=gen,
                lookup=key_lookup(None)).report
    assert local.outcomes[0].status == RESTORED and rows(paths) == before
    units = json.loads((paths.pack_dir / "persona/report.json").read_text())["subjects"][0]["example_units"]
    assert units == [e.unit for e in report.outcomes[0].material.examples]
    assert len(units) == len(before["Alice", "lines"][0].splitlines())
    changed = replace(pack, wording={**pack.wording, "host.role": "New role"})
    failed = run(changed, paths, endpoints_file, FakeEndpoint(recorded("responses_ok.json")),
                 gen=replace(generator_mod.load(changed), identity_fields=("home",)), only=["host"]).report
    assert failed.version == report.version and failed.host_version != report.host_version
    assert failed.outcomes[0].status == FAILED and rows(paths) == before
    assert RawCache(paths.pack_dir / "persona/raw").load("host", report.host_version)


def test_source_review_uses_the_same_evidence_and_only_publishes_the_final(toy, paths, endpoints_file):
    gen = replace(GEN, review="Check the draft against the source.")
    ep = FakeEndpoint(recorded("responses_prescriptive.json"), recorded("responses_ok.json"))
    report = run(toy, paths, endpoints_file, ep, gen=gen, only=["Alice"]).report
    first, final = (body["input"] for body in ep.bodies)
    assert final[0]["content"].endswith(gen.review)
    evidence, draft = final[1]["content"].rsplit("\n\n", 1)
    assert evidence == first[1]["content"] and json.loads(draft) == output_of("responses_prescriptive.json")
    before = rows(paths)
    assert before["Alice", "system"] == (output_of("responses_ok.json")["system_prompt"], report.version)
    assert report.outcomes[0].attempts == 2 and report.usage.input > 1200
    same = run(toy, paths, endpoints_file, FakeEndpoint(), gen=gen, only=["Alice"]).report
    assert same.outcomes[0].status == RESUMED
    bad = FakeEndpoint(recorded("responses_ok.json"), recorded("responses_prescriptive.json"))
    changed = run(toy, paths, endpoints_file, bad, gen=replace(gen, review="Verify."), only=["Alice"]).report
    assert changed.version != report.version and changed.outcomes[0].status == FAILED
    rejected = FakeEndpoint(recorded("responses_ok.json"), (400, {"error": {"message": "invalid"}}))
    error = run(toy, paths, endpoints_file, rejected, gen=gen, force=True, only=["Alice"]).report
    assert error.outcomes[0].status == ERROR and error.outcomes[0].attempts == 2
    assert error.usage.input == 1200
    assert rows(paths) == before
    # Selection mode admits only uniquely located own words. Extra draft
    # fields, invented words and the preceding speaker never become evidence.
    selection = recorded("responses_ok.json")
    msg = next(i for i in selection["output"] if i["type"] == "message")
    msg["content"][0]["text"] = json.dumps({
        "anchors": ["Then we wait", "The boats", "invented", 1, "Then we wait", "Good"],
        "system_prompt": "forged",
    })
    ep = FakeEndpoint(selection, recorded("responses_ok.json"))
    study = generator_mod.SpeechStudy("Find excerpts.", "Single.", "Group.")
    with pytest.raises(ValueError, match="requires selection and review"):
        replace(GEN, study=study)
    assert study.guidance(members=("A", "B"), contexts=1).split() == ["Group.", "Single."]
    source = replace(gen, study=study)
    picked = run(toy, paths, endpoints_file, ep, gen=source, only=["Alice"]).report
    first, last = (body["input"] for body in ep.bodies)
    assert first[0]["content"] == source.study.selection
    evidence, notes = last[1]["content"].rsplit("\n\n", 1)
    assert evidence == first[1]["content"] and "forged" not in notes
    passages = json.loads(notes)["excerpts"]
    assert [(r["before"], r["speech"]) for r in passages] == [
        ("Bob: The boats are late again.", "Then we wait.")]
    assert picked.outcomes[0].status == WRITTEN and picked.version != report.version
    assert rows(paths)["Alice", "system"][0] == before["Alice", "system"][0]



def test_run_writes_passing_people_and_reports_the_rest(toy, paths, endpoints_file):
    replies = {"Alice": "responses_ok.json", "Bob": "responses_prescriptive.json",
               "Carol": "responses_meta_leak.json", "Frank": "responses_ok.json",
               "Gil": "responses_ok.json"}

    def reply(body: dict) -> dict:
        user = body["input"][1]["content"]
        subject = user.split("\n", 1)[0].removeprefix("Person: ")
        return recorded(replies.get(subject, "responses_host.json"))

    ep = FakeEndpoint(reply)
    result = run(toy, paths, endpoints_file, ep)
    rep = result.report
    status = {o.subject: o.status for o in rep.outcomes}
    assert status == {"Alice": WRITTEN, "Bob": FAILED, "Carol": FAILED, "Dan": SKIPPED,
                      "Erin": SKIPPED, "Frank": WRITTEN, "Gil": WRITTEN, "host": WRITTEN}
    assert len(ep.requests) == 6  # one call per eligible subject; none for Dan or Erin
    assert rep.meta_leak == 1 and rep.prescriptive_rate == round(1 / 6, 4)
    assert rep.missing == ["Bob", "Carol", "Dan", "Erin"]
    assert [o.subject for o in rep.skipped] == ["Dan", "Erin"]

    r = rows(paths)
    assert r[("Alice", "system")][0].startswith("You are Alice")
    assert r[("Alice", "tone")][0].count("\n") == 2
    assert r[("Alice", "system")][1] == rep.version
    assert ("Bob", "system") not in r
    assert {sl for (s, sl) in r if s == "host"} >= {"system", "tone", "capability",
                                                     "in_world", "meta"}

    # The prompt the model saw keeps the placeholder and states the budgets.
    sent = ep.bodies[0]["input"]
    assert PLACEHOLDER in sent[1]["content"] and PLACEHOLDER in sent[0]["content"]
    assert "3 to 4" in sent[0]["content"] and "{" not in sent[0]["content"].split("Fields:")[1]

    report = json.loads((paths.pack_dir / "persona" / "report.json").read_text())
    assert report["figures"] == {"persona.meta_leak": 1, "prescriptive.rate": round(1 / 6, 4)}
    assert any("prescriptive" in r for s in report["subjects"] if s["subject"] == "Bob"
               for r in s["reasons"])
    erin = next(s for s in report["subjects"] if s["subject"] == "Erin")
    assert erin["status"] == SKIPPED and "min_own_units" in erin["reasons"][0]
    md = (paths.pack_dir / "persona" / "REPORT.md").read_text()
    assert "| Erin | skipped |" in md and "skipped for insufficient evidence: 2" in md
    assert KEY not in json.dumps(report)


def test_resume_skips_current_rows_and_restores_from_the_cache(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice", "Ally"])  # alias resolves to Alice
    assert len(ep.requests) == 1

    again = run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert [o.status for o in again.report.outcomes] == [RESUMED]
    assert len(ep.requests) == 1  # no call, and no key needed

    # `forge build` recreates the folio: the raw cache restores the rows without a call.
    build_folio(paths.folio)
    restored = run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert [o.status for o in restored.report.outcomes] == [RESTORED]
    assert ("Alice", "system") in rows(paths) and len(ep.requests) == 1

    forced = run(toy, paths, endpoints_file, ep, only=["Alice"], force=True)
    assert [o.status for o in forced.report.outcomes] == [WRITTEN] and len(ep.requests) == 2


def test_a_correction_wins_over_the_cached_reply_without_a_call(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    cached = output_of("responses_ok.json")
    fixed = {"system_prompt": "You are Alice, and a hand-written line replaces the rest.",
             "tone_rules": ["Short.", "Dry.", "Warm underneath."]}
    gen = replace(GEN, corrections={
        "Alice": Correction(reason="the reply was too cold", fields=fixed,
                            lines=("A line of her own.",))})

    # Rows already in the folio get the correction without a call; the version is the same.
    again = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=gen,
                lookup=key_lookup(None))
    assert [o.status for o in again.report.outcomes] == [RESTORED]
    r = rows(paths)
    assert r[("Alice", "system")][0] == fixed["system_prompt"]
    assert r[("Alice", "tone")][0] == "\n".join(fixed["tone_rules"])
    assert r[("Alice", "capability")][0] == cached["capability_line"]
    assert r[("Alice", "system")][1] == again.report.version
    assert len(ep.requests) == 1

    # A rebuilt folio is restored from the cache, which still holds the model's own text.
    build_folio(paths.folio)
    restored = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=gen,
                   lookup=key_lookup(None))
    assert [o.status for o in restored.report.outcomes] == [RESTORED]
    assert rows(paths)[("Alice", "system")][0] == fixed["system_prompt"]
    assert RawCache(paths.pack_dir / "persona" / "raw").entry("Alice")["output"] == cached
    assert len(ep.requests) == 1

    # Once the rows carry it, the next run has nothing to do.
    third = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=gen, lookup=key_lookup(None))
    assert [o.status for o in third.report.outcomes] == [RESUMED]

    # A failed correction must leave the last approved revision available.
    before = rows(paths)
    bad = replace(GEN, corrections={"Alice": Correction(
        reason="x", fields={"system_prompt": ""})})
    result = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=bad, lookup=key_lookup(None))
    assert result.report.outcomes[0].status == FAILED and rows(paths) == before


def test_a_new_generator_version_regenerates(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    first = run(toy, paths, endpoints_file, ep, only=["Alice"]).report.version
    edited = replace(GEN, system=GEN.system + "\n")
    second = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=edited).report.version
    assert first != second and len(ep.requests) == 2
    assert {v for (s, _sl), (_b, v) in rows(paths).items() if s == "Alice"} == {second}


def test_adopt_takes_earlier_replies_as_current_without_a_call(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    first = run(toy, paths, endpoints_file, ep, only=["Alice"]).report.version
    # A change to the host's text moves every version; without --adopt that is a new call.
    edited = replace(GEN, host_system=GEN.host_system + "\n")
    bad = replace(edited, corrections={"Alice": Correction(reason="invalid", fields={"system_prompt": ""})})
    rejected = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=bad, adopt=first,
                   lookup=key_lookup(None))
    assert rejected.report.outcomes[0].status == FAILED
    assert rows(paths)["Alice", "system"][1] == first
    assert RawCache(paths.pack_dir / "persona/raw").entry("Alice")["generator_version"] == first
    adopted = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=edited, adopt=first,
                  lookup=key_lookup(None))
    assert [o.status for o in adopted.report.outcomes] == [RESUMED]
    assert adopted.report.version != first and len(ep.requests) == 1
    assert {v for (s, _sl), (_b, v) in rows(paths).items() if s == "Alice"} == {
        adopted.report.version}
    cached = RawCache(paths.pack_dir / "persona" / "raw").entry("Alice")
    assert cached["generator_version"] == adopted.report.version
    # The host is never adopted: its own text is what changed.
    hep = FakeEndpoint(recorded("responses_host.json"))
    host = run(toy, paths, endpoints_file, hep, only=["host"], gen=GEN)
    assert [o.status for o in host.report.outcomes] == [WRITTEN]
    with pytest.raises(UsageError, match="Only roster"):
        run(toy, paths, endpoints_file, hep, only=["host"], gen=edited, adopt=host.report.version)
    moved = run(toy, paths, endpoints_file, hep, gen=edited, adopt=host.report.version,
                lookup=key_lookup(None))
    assert not moved.report.outcomes and len(hep.requests) == 1


def test_failing_regeneration_preserves_approved_rows_and_cache(toy, paths, endpoints_file):
    run(toy, paths, endpoints_file, FakeEndpoint(recorded("responses_ok.json")), only=["Alice"])
    before = rows(paths)
    cache = RawCache(paths.pack_dir / "persona/raw")
    original = cache.entry("Alice")
    failed = run(toy, paths, endpoints_file, FakeEndpoint(recorded("responses_prescriptive.json")),
                 only=["Alice"], force=True)
    assert failed.report.outcomes[0].status == FAILED
    assert rows(paths) == before and cache.entry("Alice") == original


def test_call_errors_leave_rows_alone_and_exit_nonzero(toy, paths, endpoints_file):
    run(toy, paths, endpoints_file, FakeEndpoint(recorded("responses_ok.json")), only=["Alice"])
    ep = FakeEndpoint((400, {"error": {"message": "bad request"}}))
    rep = run(toy, paths, endpoints_file, ep, only=["Alice"], force=True).report
    assert rep.outcomes[0].status == "error" and "400" in rep.outcomes[0].reasons[0]
    assert ("Alice", "system") in rows(paths)


def message_of(output: dict) -> dict:
    """An Anthropic-style reply carrying `output` as the structured answer."""
    return {"id": "msg_1", "type": "message", "role": "assistant", "model": "model-a",
            "stop_reason": "end_turn", "stop_sequence": None,
            "content": [{"type": "thinking", "thinking": "Considering.", "signature": "sig=="},
                        {"type": "text", "text": json.dumps(output)}],
            "usage": {"input_tokens": 100, "cache_read_input_tokens": 50,
                      "cache_creation_input_tokens": 10, "output_tokens": 300}}


def test_messages_wire_run_and_request_shape(toy, paths, endpoints_file):
    ep = FakeEndpoint(message_of(output_of("responses_ok.json")))
    result = run(toy, paths, endpoints_file, ep, wire="messages", only=["Alice"])
    outcome = result.report.outcomes[0]
    assert outcome.status == WRITTEN
    assert outcome.usage.as_dict() == {"input": 160, "cached": 50, "output": 300, "reasoning": 0}
    req = ep.requests[0]
    assert str(req.url) == "https://llm.example.invalid/v1/messages"
    assert req.headers["x-api-key"] == KEY and "authorization" not in req.headers
    body = ep.bodies[0]
    assert body["thinking"] == {"type": "adaptive"}
    assert body["output_config"]["effort"] == "high"
    assert body["output_config"]["format"]["type"] == "json_schema"
    assert body["messages"][0]["role"] == "user" and PLACEHOLDER in body["system"]
    assert ("Alice", "system") in rows(paths)


def test_messages_wire_refusal_is_final(toy, paths, endpoints_file):
    refusal = {**message_of({}), "stop_reason": "refusal"}
    ep = FakeEndpoint(refusal)
    rep = run(toy, paths, endpoints_file, ep, wire="messages", only=["Alice"]).report
    assert rep.outcomes[0].status == "error" and "refused" in rep.outcomes[0].reasons[0]
    assert len(ep.requests) == 1


def test_messages_probe_records_the_sdk_arguments(toy, paths, endpoints_file):
    ep = FakeEndpoint(message_of(output_of("responses_ok.json")))
    run(toy, paths, endpoints_file, ep, wire="messages", probe=True)
    raw = json.loads(next((paths.pack_dir / "persona" / "probe").glob("Alice-*.json")).read_text())
    assert raw["request"]["path"] == "messages"
    assert raw["request"]["body"]["thinking"] == {"type": "adaptive"}
    assert KEY not in json.dumps(raw)


def test_endpoints_accept_messages_and_cache_write_price():
    e = Endpoints.from_toml(ENDPOINTS.format(wire="messages").replace(
        "forced_tool = true", "forced_tool = false\nprice_in_cache_write = 1.25"))
    assert e.profiles[0].wire_api == "messages"
    assert e.profiles[0].models[0].price_in_cache_write == 1.25


def test_request_billing_selects_the_larger_budgets():
    e = Endpoints.from_toml(ENDPOINTS.format(wire="chat").replace(
        "forced_tool = true", "forced_tool = true\nbilling = \"request\""))
    role = e.roles.persona
    assert e.profiles[0].models[0].billing == "request" and e.per_request(role)
    p = Persona().billed(e.per_request(role))
    assert (p.material_tokens, p.story_tokens) == (10000, 5000)
    assert Persona().billed(False) == Persona()
    for billed in (False, True):
        roomy = Persona.load(None, context_window=90000, per_request=billed)
        assert roomy.material_tokens == roomy.story_tokens == 74000
        assert Persona.load(None, context_window=32000, per_request=billed) == Persona().billed(billed)
    token = Endpoints.from_toml(ENDPOINTS.format(wire="chat"))
    assert not token.per_request(token.roles.persona)
    with pytest.raises(EndpointsError):
        Endpoints.from_toml(ENDPOINTS.format(wire="chat").replace(
            "forced_tool = true", "billing = \"free\""))


def test_endpoints_accept_emulated_tools():
    e = Endpoints.from_toml(ENDPOINTS.format(wire="chat").replace(
        "forced_tool = true", "forced_tool = true\nnative_tools = false"))
    assert e.profiles[0].models[0].native_tools is False
    with pytest.raises(EndpointsError):
        Endpoints.from_toml(ENDPOINTS.format(wire="chat").replace(
            "forced_tool = true", "native_tools = \"no\""))


def test_probe_writes_readable_files(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("chat_ok.json"))
    result = run(toy, paths, endpoints_file, ep, wire="chat", probe=True)
    assert [o.subject for o in result.report.outcomes] == ["Alice", "Bob", "Carol", "Frank",
                                                            "Gil"]
    probe = paths.pack_dir / "persona" / "probe"
    md = sorted(probe.glob("*.md"))
    assert len(md) == 5 and len(list(probe.glob("*.json"))) == 5
    alice = next(p for p in md if p.name.startswith("Alice-")).read_text()
    for part in ("## Inputs", "## Outputs", "## Gates", "### system_prompt", "- pass",
                 "Alice (Winter)", "sampled of"):
        assert part in alice
    raw = json.loads(next(probe.glob("Alice-*.json")).read_text())
    assert raw["request"]["path"] == "chat/completions"
    assert raw["response"]["usage"]["prompt_tokens"] == 900
    assert KEY not in json.dumps(raw)
    assert (paths.pack_dir / "persona" / "PROBE_REPORT.md").exists()


def test_only_rejects_unknown_names(toy, paths, endpoints_file):
    with pytest.raises(UsageError, match="no person named"):
        run(toy, paths, endpoints_file, FakeEndpoint(), only=["Nobody"])
    with pytest.raises(UsageError, match="does not generate the host"):
        run(toy, paths, endpoints_file, FakeEndpoint(), only=["host"], gen=DEFAULT)


def test_only_refuses_a_person_without_words_of_their_own(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    with pytest.raises(UsageError, match="Erin gets no persona: 0 voice or dialogue") as exc:
        run(toy, paths, endpoints_file, ep, only=["Alice", "Erin"])
    assert "min_own_units" in exc.value.hint and not ep.requests


def test_a_skipped_person_loses_rows_an_older_rule_wrote(toy, paths, endpoints_file, tmp_path):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    off = tmp_path / "params.toml"
    off.write_text("[persona]\nmin_own_units = 0\n")
    execute(toy, paths, endpoints_path=endpoints_file("responses"), transport=ep.transport,
            counter=estimate_tokens, generator=GEN, params_path=off, lookup=key_lookup(),
            only=["Erin"])
    assert ("Erin", "system") in rows(paths)
    rep = run(toy, paths, endpoints_file, ep, gen=DEFAULT).report
    assert {o.subject: o.status for o in rep.outcomes}["Erin"] == SKIPPED
    assert not any(s == "Erin" for s, _sl in rows(paths)) and len(ep.requests) == 6  # Erin once, then 5 eligible
    with open_db(paths) as db:
        db.execute("DELETE FROM unit_persons WHERE person_id='Alice' AND chunk_id NOT IN "
                   "(SELECT id FROM chunks WHERE text LIKE '%boats are late%')")
        db.execute("UPDATE chunks SET span_of='borrowed' WHERE text LIKE '%boats are late%'")
    excluded = replace(DEFAULT, excluded_speakers={"borrowed": ("Alice",)})
    preview = run(toy, paths, endpoints_file, ep, gen=excluded, stale=True, only=["Alice"])
    assert preview.stale.retired == ["Alice"] and ("Alice", "system") in rows(paths)
    rep = run(toy, paths, endpoints_file, ep, gen=excluded, stale=True, regenerate=True).report
    assert rep.outcomes[0].status == SKIPPED and ("Alice", "lines") not in rows(paths)
    assert len(ep.requests) == 6


def test_the_default_generator_without_host_skips_it(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    rep = run(toy, paths, endpoints_file, ep, gen=DEFAULT).report
    assert "host" not in {o.subject for o in rep.outcomes}


def test_params_override_from_toml(tmp_path):
    path = tmp_path / "params.toml"
    path.write_text("[persona]\nprompt_tokens = 500\ntone_rules = [2, 6]\nunknown = 1\n")
    p = Persona.load(path)
    assert p.prompt_tokens == 500 and p.tone_rules == (2, 6) and p.capability_chars == 40
    assert p.min_own_units == 1
    assert Persona.load(tmp_path / "missing.toml") == Persona()


def test_no_network_even_without_the_mock():
    with pytest.raises(RuntimeError, match="network"):
        httpx.get("https://llm.example.invalid/v1/models")


# --------------------------------------------------------------------------- #
# staleness
# --------------------------------------------------------------------------- #


def edit_unit(paths: Paths, old_id: str, new_id: str, text: str) -> None:
    """What a rebuilt folio looks like when a unit's text changed: its id is a content
    hash, so the old id is gone and a new one stands in its place."""
    import sqlite3
    db = sqlite3.connect(paths.folio)
    try:
        with db:
            db.execute("UPDATE chunks SET id=?, text=? WHERE id=?", (new_id, text, old_id))
            db.execute("UPDATE unit_persons SET chunk_id=? WHERE chunk_id=?", (new_id, old_id))
    finally:
        db.close()


def add_alice_line(paths: Paths) -> None:
    import sqlite3
    db = sqlite3.connect(paths.folio)
    try:
        with db:
            db.execute(
                "INSERT INTO chunks(id, ord, template, page, revid, title, header, text, chars, "
                "span_of, span_from, span_to) VALUES('dialogue:0099', 99, 'dialogue', 'Chapter 7', "
                "1, 'Chapter 7', '', 'Alice: A new line.', 18, 'Chapter 7', 99, 99)")
            db.execute("INSERT INTO unit_persons(chunk_id, person_id) VALUES('dialogue:0099', "
                       "'Alice')")
    finally:
        db.close()


def stale_run(toy, paths, endpoints_file, ep, **kw):
    return run(toy, paths, endpoints_file, ep, stale=True, **kw)


def test_a_written_persona_records_what_it_was_made_from(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    entry = RawCache(paths.pack_dir / "persona" / "raw").entry("Alice")
    assert entry is not None
    source = entry["source"]
    assert "voice:0004" in source["sent"] and set(source["sent"]) <= set(source["attributed"])


def test_unchanged_material_is_not_stale(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    build_folio(paths.folio)  # a rebuild from an unchanged corpus
    res = stale_run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert res.stale is not None
    assert (res.stale.stale, res.stale.new_only, res.stale.current) == ([], [], 1)
    assert len(ep.requests) == 1  # listing calls nothing
    md = (paths.pack_dir / "persona" / "STALE.md").read_text()
    assert "stale: 0" in md and res.written == [paths.pack_dir / "persona" / "STALE.md"]


def test_a_changed_sent_unit_makes_the_persona_stale(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    build_folio(paths.folio)
    edit_unit(paths, "voice:0004", "voice:0004x", "Good evening. The lamp is out.")
    res = stale_run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    row = res.stale.stale[0]
    assert (row.subject, row.changed, res.stale.new_only) == ("Alice", 1, [])
    assert "| Alice |" in (paths.pack_dir / "persona" / "STALE.md").read_text()
    restored = run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert restored.report.outcomes[0].status == ERROR
    edited = replace(GEN, system=GEN.system + "\n")
    refused = run(toy, paths, endpoints_file, ep, only=["Alice"], gen=edited, adopt=res.stale.version,
                  lookup=key_lookup(None))
    assert refused.report.outcomes[0].status == ERROR and len(ep.requests) == 1
    assert not rows(paths)
    assert RawCache(paths.pack_dir / "persona/raw").entry("Alice")["generator_version"] == res.stale.version


def test_only_new_units_is_the_weak_signal_listed_apart(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    build_folio(paths.folio)
    add_alice_line(paths)
    res = stale_run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert res.stale.stale == [] and res.stale.to_regenerate == []
    assert [(r.subject, r.changed, r.new) for r in res.stale.new_only] == [("Alice", 0, 1)]


def test_a_changed_unit_that_was_never_sent_does_not_count(paths, tmp_path):
    db = open_db(paths)
    cache = RawCache(tmp_path / "raw")
    mat = for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ")
    sent = sorted(mat.sent)
    cache.save("Alice", "v1", {}, {}, {}, {"sent": sent, "attributed": sent + ["profile:0abc"]})
    material_of = stale_mod.current_material(db, GEN, ": ")
    res = stale_mod.check(db, cache, "v1", ["Alice"], material_of)
    assert res.current == 1 and not res.stale  # "profile:0abc" is not in the folio, unsent
    # The chunk survives, but it is no longer evidence for this speaker.
    db.execute("DELETE FROM unit_persons WHERE person_id='Alice' AND chunk_id='voice:0004'")
    assert stale_mod.check(db, cache, "v1", ["Alice"], material_of).stale[0].changed == 1


def test_never_generated_no_record_and_older_versions_are_told_apart(paths, tmp_path):
    db = open_db(paths)
    cache = RawCache(tmp_path / "raw")
    cache.save("Alice", "v1", {}, {}, {}, None)  # written before sources were recorded
    cache.save("Bob", "v0", {}, {}, {}, {"sent": [], "attributed": []})
    material_of = stale_mod.current_material(db, GEN, ": ")
    res = stale_mod.check(db, cache, "v1", ["Alice", "Bob", "Carol", "Dan"], material_of)
    assert res.no_record == ["Alice"] and res.older_version == 1
    assert res.never == ["Carol"]  # Dan has no material at all, so there is nothing to make


def test_regenerate_calls_only_the_stale_ones(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice", "Frank"])
    assert len(ep.requests) == 2
    build_folio(paths.folio)
    edit_unit(paths, "voice:0004", "voice:0004x", "Good evening. The lamp is out.")
    res = run(toy, paths, endpoints_file, ep, stale=True, regenerate=True)
    assert [(o.subject, o.status) for o in res.report.outcomes] == [("Alice", WRITTEN)]
    assert len(ep.requests) == 3
    assert (paths.pack_dir / "persona" / "STALE.md").exists()
    # The new reply records the new sources, so it is current again.
    again = stale_run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert again.stale.stale == [] and again.stale.current == 1


def test_regenerate_needs_stale(toy, paths, endpoints_file):
    with pytest.raises(UsageError, match="--stale"):
        run(toy, paths, endpoints_file, FakeEndpoint(recorded("responses_ok.json")),
            regenerate=True)


def test_the_cli_lists_stale_personas_without_a_key(toy, paths, endpoints_file, monkeypatch):
    import typer
    from rich.console import Console
    from typer.testing import CliRunner

    from sermo_forge.persona import cli
    from sermo_forge.persona import generator as gen_mod

    monkeypatch.setattr(gen_mod, "load", lambda _pack: GEN)
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    build_folio(paths.folio)
    edit_unit(paths, "voice:0004", "voice:0004x", "Good evening. The lamp is out.")

    app = typer.Typer()
    cli.register(app, resolve=lambda _p, _h: (toy, paths),
                 die=lambda m, h: pytest.fail(f"{m} {h}"), console=Console(width=200))
    out = CliRunner().invoke(app, ["--stale", "--endpoints", str(endpoints_file())])
    assert out.exit_code == 0, out.output
    assert "stale 1" in out.output and "STALE.md" in out.output
    assert len(ep.requests) == 1


def test_a_budget_cut_keeps_voice_from_every_form(paths):
    db = open_db(paths)
    voices = [i for i in for_person(db, "Alice", GEN, Persona(material_tokens=10**6, story_tokens=0),
                                    estimate_tokens, ": ").items if i.kind == "voice"]
    room = sum(i.tokens for i in voices[:2]) + sum(
        i.tokens for i in for_person(db, "Alice", GEN, Persona(), estimate_tokens, ": ").items
        if i.kind == "card")
    mat = for_person(db, "Alice", GEN, Persona(material_tokens=room, story_tokens=0),
                     estimate_tokens, ": ")
    forms = {i.form_page for i in mat.items if i.kind == "voice"}
    assert forms == {"Alice", "Alice (Winter)"}


# --------------------------------------------------------------------------- #
# example lines: the person's own words, picked without the model
# --------------------------------------------------------------------------- #


def lines_of(forms: dict[str, tuple[int, int]], words: int = 12) -> tuple[list[Example], list[str]]:
    """Synthetic candidates: per form, (voice count, story count), each line its own scene."""
    cands, scenes = [], []
    for form, (voices, stories) in forms.items():
        for kind, n in (("voice", voices), ("story", stories)):
            for i in range(n):
                cands.append(Example(form, kind, f"{form} {kind} line {i} " + "word " * words,
                                     words + 6, f"{kind}:{form}:{i}"))
                scenes.append(f"{kind} {i}")
    return cands, scenes


def pick(forms, p=None, drops=()):
    p = p or Persona()
    cands, scenes = lines_of(forms)
    rank = {f: i for i, f in enumerate(forms)}
    return select_examples(cands, scenes, rank, p, [re.compile(d) for d in drops])


def test_examples_are_deterministic_and_spread_over_forms_and_kinds():
    forms = {"A": (30, 30), "B": (30, 30), "C": (3, 0)}
    got = pick(forms)
    assert got == pick(forms) and len(got) == Persona().example_lines
    assert {e.form_page for e in got} == {"A", "B", "C"}
    assert {e.kind for e in got if e.form_page == "A"} == {"voice", "story"}
    # Spread inside a group, not the first lines of it.
    a_voice = sorted(int(e.text.split()[3]) for e in got if e.form_page == "A" and e.kind == "voice")
    assert a_voice[-1] > 10

    candidates, scenes = lines_of(forms)
    chosen = select_examples(candidates, scenes, {"A": 0, "B": 1, "C": 2}, Persona(), [],
                             exclude=("voice line 1 ",),
                             prefer=(re.compile("voice 1"), re.compile("voice 0")))
    assert {e.form_page for e in chosen if "voice line 0 " in e.text} == set(forms)
    assert not any("voice line 1 " in e.text for e in chosen)
    assert len({e.text for e in chosen}) == len(got)


def test_examples_respect_count_and_token_budget():
    forms = {"A": (30, 30)}
    assert len(pick(forms, Persona(example_lines=3))) == 3
    one = pick(forms, Persona(example_lines=1))[0].tokens
    tight = Persona(example_tokens=one * 4 + 1)
    got = pick(forms, tight)
    assert sum(e.tokens for e in got) <= tight.example_tokens and len(got) == 4


def test_examples_skip_interjections_long_lines_prompts_and_repeated_scenes():
    short = Example("A", "voice", "Hmph.", 3, "v1")
    long_ = Example("A", "story", "word " * 300, 300, "s1")
    prompt = Example("A", "story", "[Tap to continue]", 12, "s2")
    ok = Example("A", "voice", "Stay by the stove tonight, it is cold.", 12, "v2")
    twin = Example("A", "voice", "Stay near the stove tonight, it is cold.", 12, "v3")
    got = select_examples([short, long_, prompt, ok, twin], ["a", "b", "c", "d", "d"],
                          {"A": 0}, Persona(), [re.compile(r"\[.*\]")])
    assert got == [ok]


def test_material_picks_examples_from_the_folio_and_counts_their_units_as_sent(paths):
    db = open_db(paths)
    mat = for_person(db, "Alice", GEN, Persona(example_min_tokens=1), estimate_tokens, ": ")
    texts = [e.text for e in mat.examples]
    assert "Good evening, <reader>. The lamp is lit." in texts
    assert f"Good morning, Dr.{PLACEHOLDER}." in texts  # placeholder kept verbatim
    assert {e.form_page for e in mat.examples} == {"Alice", "Alice (Winter)"}
    assert {e.unit for e in mat.examples} <= mat.sent
    without = for_person(db, "Alice", replace(GEN, example_drops=(r"Good morning,.*",)),
                         Persona(example_min_tokens=1), estimate_tokens, ": ")
    assert not any(e.text.startswith("Good morning,") for e in without.examples)
    assert without.prompt_units == mat.prompt_units and without.story == mat.story
    lean = for_person(db, "Alice", GEN, Persona(material_tokens=1, story_tokens=0),
                      estimate_tokens, ": ")
    assert {e.unit for e in lean.examples} <= lean.sent  # even when the budget cut them
    assert not stale_mod.source_of(lean)["sent"]
    db.execute("DELETE FROM unit_persons WHERE person_id='Alice' AND chunk_id!='voice:0004'")
    sparse = replace(GEN, example_ends=".!?", listener_terms=(PLACEHOLDER,))
    mat = for_person(db, "Alice", sparse, Persona(example_min_tokens=1), estimate_tokens, ": ")
    assert [(e.unit, e.text) for e in mat.examples] == [("voice:0004", "The lamp is lit.")]
    blocked = replace(sparse, example_drops=(r"The lamp.*",))
    assert not for_person(db, "Alice", blocked, Persona(), estimate_tokens, ": ").examples
    sparse = replace(sparse, example_address=r"(?:^| )([A-Z][a-z]+),", quotes=(("«", "»"),))
    db.execute("UPDATE chunks SET text=? WHERE id='voice:0004'",
               ("Alice, «Stop. Borrowed sentence. Wait.» End. The lamp is still lit.",))
    mat = for_person(db, "Alice", sparse, Persona(example_min_tokens=1), estimate_tokens, ": ")
    assert [ex.text for ex in mat.examples] == ["The lamp is still lit."]
    db.execute("UPDATE chunks SET template='dialogue',text=? WHERE id='voice:0004'",
               ("Guide: Come.\nAlice: Guide, take care.\nAlice: I saw Guide earlier.",))
    mat = for_person(db, "Alice", sparse, Persona(example_min_tokens=1), estimate_tokens, ": ")
    assert [ex.text for ex in mat.examples] == ["I saw Guide earlier."]



def test_lines_are_stored_with_the_rows_and_restored_from_the_cache(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("responses_ok.json"))
    run(toy, paths, endpoints_file, ep, only=["Alice"])
    r = rows(paths)
    body, version = r[("Alice", "lines")]
    assert "Cold tonight. Stay near the stove." in body.split("\n")
    assert version == r[("Alice", "system")][1]
    assert not any(slot == "fallback" for _s, slot in r)

    build_folio(paths.folio)
    assert ("Alice", "lines") not in rows(paths)
    restored = run(toy, paths, endpoints_file, ep, only=["Alice"], lookup=key_lookup(None))
    assert [o.status for o in restored.report.outcomes] == [RESTORED]
    assert rows(paths)[("Alice", "lines")][0] == body


def test_probe_report_shows_the_example_lines(toy, paths, endpoints_file):
    ep = FakeEndpoint(recorded("chat_ok.json"))
    run(toy, paths, endpoints_file, ep, wire="chat", probe=True, only=["Alice"])
    probe = paths.pack_dir / "persona" / "probe"
    md = next(probe.glob("Alice-*.md")).read_text()
    assert "## Example lines" in md and "Cold tonight. Stay near the stove." in md
    assert "Cold tonight. Stay near the stove." in next(probe.glob("Alice-*.json")).read_text()


def test_the_output_schema_has_no_fallback_line():
    assert "fallback_line" not in GEN.fields(True) + GEN.fields(False)
    assert "fallback_line" not in GEN.schema(True)["properties"]
    assert "fallback" not in GEN.system and "when unsure" not in GEN.system
