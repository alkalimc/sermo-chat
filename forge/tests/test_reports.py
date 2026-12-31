"""Product commands for refreshing metadata on a corpus with personas."""

from sermo_forge.folio import Folio


def test_wording_command_refreshes_the_folio_in_place(built, pack):
    from typer.testing import CliRunner

    from sermo_forge.cli import app

    with Folio(built.folio) as folio:
        folio.set_meta("wording", {"stale.key": "x"})
        before = folio.get_meta("build_fingerprint")
        folio.db.execute("INSERT INTO prompts(subject,slot,body,generator_version) VALUES('p','system','keep',1)")
    out = CliRunner().invoke(app, ["wording", "--pack", "toy", "--home", str(built.home)])
    assert out.exit_code == 0, out.output
    assert "Keeper" in (built.reports / "WORDING.md").read_text()
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("wording") == dict(pack.wording)
        assert folio.get_meta("build_fingerprint") == before
        assert folio.db.execute("SELECT body FROM prompts WHERE subject='p'").fetchone()[0] == "keep"


def test_vocabulary_review_tracks_fallback_and_flags_silent_gaps(pack, paths, monkeypatch):
    from dataclasses import replace

    from typer.testing import CliRunner

    from sermo_forge import cli
    from sermo_forge.wording_report import audit

    sample = replace(pack, wording={
        "locale": "zh-CN", "host.name": "Guide", "org.name": "馆", "user.you": "访客",
        "i18n.en.host.name": "Ｇuide ", "i18n.en.user.you": "Visitor",
        "i18n.en-gb.user.you": "Guest", "i18n.en.host.role": "Guide | tutor",
    })
    terms = {r.field: r for r in audit(sample)["en-gb"]}
    assert terms["user.you"].value == "Guest" and not terms["user.you"].fallback
    assert terms["host.role"].fallback == "en" and not terms["host.role"].needs_review
    assert terms["host.name"].method == "unconfirmed copy"
    assert terms["org.name"].needs_review and terms["org.name"].fallback == "source"
    assert terms["person.noun"].needs_review and terms["person.noun"].fallback == "client"
    monkeypatch.setattr(cli, "_resolve", lambda *_: (sample, paths))
    command = ["report", "vocabulary", "-l", "fr_CA"]
    assert CliRunner().invoke(cli.app, command).exit_code == 0
    report = paths.reports / "WORDING.md"
    preview = report.read_bytes()
    assert b"## fr-ca" in preview and b"Guide &#124; tutor" in preview
    assert CliRunner().invoke(cli.app, [*command, "--check"]).exit_code == 1
    assert preview == report.read_bytes() and not paths.folio.exists()


def test_the_host_picture_is_stamped_by_wording_and_stays_out_of_the_fingerprint(built, pack):
    from dataclasses import replace

    from typer.testing import CliRunner

    import sermo_forge.cli as cli

    changed = replace(pack, wiki=replace(pack.wiki, host_avatar_url="https://toy.invalid/file/other.png"))
    with Folio(built.folio) as folio:
        before = folio.get_meta("build_fingerprint")
    real = cli._resolve
    cli._resolve = lambda p, h: (changed, real(p, h)[1])
    try:
        out = CliRunner().invoke(cli.app, ["wording", "--pack", "toy", "--home", str(built.home)])
    finally:
        cli._resolve = real
    assert out.exit_code == 0, out.output
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("host_avatar_url") == "https://toy.invalid/file/other.png"
        assert folio.get_meta("build_fingerprint") == before


def test_credits_go_into_the_folio_without_moving_the_fingerprint(built, pack):
    from dataclasses import replace

    from typer.testing import CliRunner

    import sermo_forge.cli as cli
    from sermo_forge.pack import Publication

    credited = replace(pack, publication=Publication(credit_by="someone", credit_url="https://example.org/someone",
                                                     project_url="https://example.org/tool", licence="CC BY-SA 4.0"))
    expected = {"by": "someone", "url": "https://example.org/someone", "project": "https://example.org/tool",
                "licence": "CC BY-SA 4.0"}
    assert credited.publication.credits() == expected
    assert Publication(credit_by="a").credits() == {"by": "a"}
    with Folio(built.folio) as folio:
        before = folio.get_meta("build_fingerprint")
    real = cli._resolve
    cli._resolve = lambda p, h: (credited, real(p, h)[1])
    try:
        out = CliRunner().invoke(cli.app, ["wording", "--pack", "toy", "--home", str(built.home)])
    finally:
        cli._resolve = real
    assert out.exit_code == 0, out.output
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("credits") == expected
        # Who is credited is not part of what the corpus is.
        assert folio.get_meta("build_fingerprint") == before


def test_player_profile_drafts_review_and_projection_are_offline(built, pack, monkeypatch, tmp_path):
    import json
    from dataclasses import replace

    from typer.testing import CliRunner

    from sermo_forge import cli

    sample = replace(pack, wording={
        "locale": "zh-CN", "user.summary.sky": "这段旧简介不能进入请求。", "user.label.sky": "领航员",
        "i18n.en.user.summary.sky": "Old text.", "i18n.en.user.label.sky": "Pilot",
    })
    monkeypatch.setattr(cli, "_resolve", lambda *_: (sample, built))
    original = built.folio.read_bytes()
    with Folio(built.folio, readonly=True) as folio:
        key = folio.db.execute("SELECT id FROM chunks LIMIT 1").fetchone()[0]
    args = ["report", "profile", "--source", key, "--identity", "sky"]
    runner = CliRunner()
    request = runner.invoke(cli.app, args)
    assert request.exit_code == 0, request.output
    data = json.loads(json.loads(request.output)["user"])
    assert data["languages"] == {"zh-cn": "领航员", "en": "Pilot"}
    assert "旧简介" not in request.output and "Old text" not in request.output
    path = tmp_path / "draft.json"
    args += ["--draft", str(path)]
    row = {"zh-cn": "领航员负责引航。", "en": "The pilot guides ships.", "sources": [key]}
    result = {"target": data["target"], "sentences": [row]}
    path.write_text(json.dumps({**result, "target": "other"}))
    assert runner.invoke(cli.app, args).exit_code == 1
    path.write_text(json.dumps(result))
    assert "draft" in json.loads(json.loads(runner.invoke(cli.app, args).output)["user"])
    assert json.loads(runner.invoke(cli.app, [*args, "--check"]).output) == {
        "user.summary.sky": row["zh-cn"], "i18n.en.user.summary.sky": row["en"]}
    long = dict(row, en="X" * 240)
    path.write_text(json.dumps({**result, "sentences": [long]}))
    assert runner.invoke(cli.app, [*args, "--check"]).exit_code == 0
    for bad in ({"sources": ["unknown"]}, {"zh-cn": "领航员是你在这里的代号。"}, {"en": "X" * 321},
                {"zh-cn": "甲" * 141}, {"zh-cn": "领航员负责引航。船员负责划桨。"}, {"en": ""}):
        path.write_text(json.dumps({**result, "sentences": [dict(row, **bad)]}))
        assert runner.invoke(cli.app, [*args, "--check"]).exit_code == 1
    assert built.folio.read_bytes() == original
