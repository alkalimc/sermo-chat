"""Desktop-only metadata and persona commands."""
import json
import sqlite3
from pathlib import Path
from typing import Annotated

import typer

from .vocabulary import vocabulary
from .wording_report import write_report
from .corpus import refresh_metadata
from .persona import cli as persona_cli


def register_commands(cli):
    PackOpt, HomeOpt = cli.PackOpt, cli.HomeOpt

    def refresh(section: str, pack: str, home: Path | None) -> None:
        pk, paths = cli.resolve(pack, home)
        cli.need(paths.folio, "folio")
        try:
            refresh_metadata(paths.folio, pk, section)
        except (ValueError, sqlite3.Error) as exc:
            cli.die(str(exc), "run forge build")
        if section == "wording":
            try:
                write_report(pk, paths.reports)
            except OSError as exc:
                cli.die(f"Folio already updated. Could not write WORDING.md: {exc}",
                        "fix the reports directory and run forge report vocabulary")
        count = len(vocabulary(pk.wording)) if section == "wording" else len(pk.extensions)
        label = "wording keys" if section == "wording" else "extensions"
        cli.console.print(f"[green]{paths.folio}[/green]  {count} {label}")

    @cli.app.command()
    def wording(pack: PackOpt = "", home: HomeOpt = None) -> None:
        """Refresh wording, credits, holidays and the host picture on a matching folio."""
        refresh("wording", pack, home)

    @cli.app.command()
    def extensions(pack: PackOpt = "", home: HomeOpt = None) -> None:
        """Replace static extension data on a matching folio, keeping its personas."""
        refresh("extensions", pack, home)

    @cli.report_app.command("wording")
    def report_wording(
        out: Annotated[Path, typer.Argument(help="JSON file to write.")],
        pack: PackOpt = "",
        home: HomeOpt = None,
    ) -> None:
        """Export the pack's wording as JSON, for the UI's browser preview (dev only)."""
        pk, _ = cli.resolve(pack, home)
        words = vocabulary(pk.wording)
        out.write_text(json.dumps(words, ensure_ascii=False, indent=1, sort_keys=True)
                       + "\n", encoding="utf-8")
        cli.console.print(f"[green]{out}[/green]  {len(words)} keys")


    @cli.report_app.command("vocabulary")
    def report_vocabulary(
        pack: PackOpt = "",
        home: HomeOpt = None,
        language: Annotated[list[str] | None, typer.Option(
            "--language", "-l", help="Also check this language even when absent. Repeatable."
        )] = None,
        check: Annotated[bool, typer.Option("--check", help="Fail on missing or unconfirmed translations.")] = False,
    ) -> None:
        """Trace rules and review translations in reports/WORDING.md. No folio required."""
        pk, paths = cli.resolve(pack, home)
        try:
            issues = write_report(pk, paths.reports, language or ())
        except (OSError, ValueError) as exc:
            cli.die(str(exc))
        cli.console.print(f"{paths.reports / 'WORDING.md'}  {issues} review items")
        if check and issues:
            raise typer.Exit(1)

    persona_cli.register(cli.app, resolve=cli.resolve, die=cli.die, console=cli.console)
