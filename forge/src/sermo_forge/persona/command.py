"""The `forge persona` command body, with its dependencies injectable.

`execute` takes the key lookup and the HTTP transport as arguments, so a test can drive a
whole run (material, request, reply, gates, rows, reports) with no keychain and no
network. The CLI passes neither and gets the real ones.
"""

from __future__ import annotations

import sqlite3
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import httpx

from ..config import Paths
from ..folio import Folio
from ..pack import Pack, pack_dir
from ..report.tokens import load_counter
from . import generator as generator_mod
from . import report as report_mod
from . import stale as stale_mod
from .capacity import MAX_JOBS
from .client import Client, request
from .endpoints import Endpoints, EndpointsError, KeyLookup, persona_target
from .material import HOST, estimate_tokens
from .params import Persona
from .run import Context, Report, ineligible, probe_set, resolve_subject, roster, run
from .store import RawCache, stored_subjects
from .store import read as read_stored


class UsageError(Exception):
    def __init__(self, message: str, hint: str = "") -> None:
        super().__init__(message)
        self.hint = hint


@dataclass
class Result:
    report: Report
    written: list[Path]
    #: Set when the run was asked to compare personas with the folio (`stale`).
    stale: stale_mod.Result | None = None


#: Calls in flight at once when the persona model is billed per request.
REQUEST_JOBS = 3

def counter_for(pack: Pack) -> tuple[Callable[[str], int], str]:
    """The pack's reference tokenizer, else the documented estimate."""
    count = load_counter(pack.tokenizer, pack_dir(pack.name)) if pack.tokenizer else None
    if count is not None:
        return count, pack.tokenizer
    return estimate_tokens, "estimate (1 per wide char, 1 per 4 others)"


def execute(
    pack: Pack,
    paths: Paths,
    *,
    probe: bool = False,
    only: list[str] | None = None,
    force: bool = False,
    stale: bool = False,
    regenerate: bool = False,
    endpoints_path: Path | None = None,
    params_path: Path | None = None,
    lookup: KeyLookup | None = None,
    transport: httpx.BaseTransport | None = None,
    counter: Callable[[str], int] | None = None,
    generator: generator_mod.Generator | None = None,
    progress: Callable[[str], None] | None = None,
    jobs: int | None = None,
    adopt: str | None = None,
    retain_inputs: bool = True,
) -> Result:
    if jobs is not None and not 1 <= jobs <= MAX_JOBS:
        raise UsageError(f"--jobs must be between 1 and {MAX_JOBS}")
    if adopt is not None and (not adopt.strip() or force or regenerate or stale):
        raise UsageError("--adopt requires a version and cannot be combined with --force or --stale")
    if regenerate and not stale:
        raise UsageError("--regenerate goes with --stale", "use --force to redo a subject")
    if not paths.folio.exists():
        raise UsageError(f"no folio at {paths.folio}", "run `forge build` first")
    try:
        endpoints = Endpoints.load(endpoints_path)
    except EndpointsError as exc:
        raise UsageError(str(exc), exc.hint) from exc
    role = endpoints.roles.persona if endpoints.roles else None
    if role is None:
        raise UsageError("the endpoints file defines no `persona` role",
                         'add under [roles]: persona = { profile = "<name>", '
                         'model = "<id>", reasoning = "high" }')
    shared = paths.home / "settings.toml"
    profile = endpoints.profile(role.profile)
    assert profile is not None  # checked when parsing
    model = next((m for m in profile.models if m.id == role.model), None)
    per_request = endpoints.per_request(role)
    params = Persona.load(params_path or (shared if shared.exists() else paths.home / "params.toml"),
                          per_request=per_request, context_window=model.context_window if model else None)
    if jobs is None:
        # A request-billed proxy pays per call, not per token: overlap a few calls.
        jobs = REQUEST_JOBS if per_request else 1
    gen = generator or generator_mod.load(pack)
    if pack.synthesize_host and not gen.assistant_brief:
        raise UsageError("This pack requires the shared assistant generator")
    # Use one existing file for identity, material, placeholder and prompt writes.
    # No write transaction is held while selecting a model or waiting for a reply.
    preview = stale and not regenerate
    with Folio(paths.folio, existing=True, readonly=preview) as folio:
        db = folio.db
        try:
            folio.require_pack(pack.name, pack.version)
            raw = folio.get_meta("user_placeholder")
        except (ValueError, sqlite3.Error) as exc:
            raise UsageError(str(exc), "run forge build") from exc
        placeholder = raw if isinstance(raw, str) else ""
        version_args = dict(model=role.model, reasoning=role.reasoning, params=params,
                            placeholder=placeholder)
        version = gen.version(**version_args)
        host_version = gen.version(assistant=True, **version_args) if gen.assistant_brief else None
        if counter is not None:
            count, counter_name = counter, "injected"
        else:
            count, counter_name = counter_for(pack)

        def connect() -> Client:
            # The keychain is read only when a call is actually needed: a run that resumes
            # every subject needs no key.
            if adopt is not None:
                raise UsageError("Adoption is offline. No valid stored reply is available.")
            try:
                target = persona_target(endpoints, lookup)
            except EndpointsError as exc:
                raise UsageError(str(exc), exc.hint) from exc
            return Client(target, retries=params.retries, transport=transport,
                          rate_limit_wait_s=params.rate_limit_wait_s, on_limit=progress)

        root = paths.pack_dir / "persona"
        sep = pack.chunking.sep("label")
        subjects = _subjects(db, gen, params, probe=probe, only=only, sep=sep, stale=stale)
        found: stale_mod.Result | None = None
        listed: list[Path] = []
        if stale:
            # Comparing needs no key and no call; only regenerating does.
            skip = ineligible(db, params, gen, sep)
            found = stale_mod.check(
                db, RawCache(root / "raw"), version, [s for s in subjects if s not in skip],
                stale_mod.current_material(db, gen, sep),
                host_version=host_version)
            if skip:
                stored = stored_subjects(db, gen.fields(False))
                found.retired = [s for s in subjects if s in skip and s in stored]
            listed = [stale_mod.write(found, root)]
            if not regenerate:
                return Result(report=Report(version=version, counter=counter_name),
                              written=listed, stale=found)
            subjects, force = [*found.retired, *found.to_regenerate], True
        if adopt:
            if subjects == [HOST]:
                raise UsageError("Only roster replies can be adopted")
            subjects = _adoptable(db, RawCache(root / "raw"), subjects, adopt, gen.fields(False))
        ctx = Context(db=db, gen=gen, params=params, version=version, count=count,
                      sep=pack.chunking.sep("label"), cache=RawCache(root / "raw"),
                      connect=connect, placeholder=placeholder, force=force,
                      progress=progress, jobs=jobs, host_version=host_version,
                      retain_inputs=probe or retain_inputs, adopt=adopt)
        rep = run(ctx, subjects, counter_name)
        written = listed + report_mod.write(rep, root, probe=probe)
        if probe:
            endpoint = profile.bind(role.model)
            for o in rep.outcomes:
                schema = gen.schema(o.subject == HOST)
                written += report_mod.write_probe(
                    o, root / "probe", db=db,
                    render=lambda system, user, schema=schema: request(
                        endpoint, role, system, user, schema))
    return Result(report=rep, written=written, stale=found)


def _adoptable(db: sqlite3.Connection, cache: RawCache, subjects: list[str], old: str,
               fields: tuple[str, ...]) -> list[str]:
    """Select old replies without changing them. Settlement validates before updating."""
    selected = []
    for subject in subjects:
        if subject == HOST:
            continue
        stored = read_stored(db, subject, fields)
        if (stored and stored[0] == old) or (not stored and cache.load(subject, old) is not None):
            selected.append(subject)
    return selected


def _subjects(db: sqlite3.Connection, gen: generator_mod.Generator, params: Persona, *,
              probe: bool, only: list[str] | None, sep: str = "", stale: bool = False) -> list[str]:
    if only:
        skip = {} if stale else ineligible(db, params, gen, sep)
        picked = []
        for name in only:
            subject = resolve_subject(db, name)
            if subject is None:
                raise UsageError(f"no person named {name!r}",
                                 "use a person id, a display name, an alias, or `host`")
            if subject == HOST and not (gen.host_system and gen.host):
                raise UsageError("the pack's generator does not generate the host")
            if subject in skip:
                raise UsageError(f"{subject} gets no persona: {skip[subject]}",
                                 "a persona is written only from a person's own words; "
                                 "set persona.min_own_units in settings.toml to change the rule")
            if subject not in picked:
                picked.append(subject)
        return picked
    if probe:
        return probe_set(db, params, gen, sep) + ([HOST] if gen.assistant_brief else [])
    return roster(db) + ([HOST] if gen.host_system and gen.host is not None else [])
