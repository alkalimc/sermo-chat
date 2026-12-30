"""Offline review of a pack's vocabulary. Nothing here is serialized into a folio."""

from collections import Counter
from collections.abc import Iterable
from dataclasses import dataclass
from html import escape
from pathlib import Path
from tempfile import TemporaryDirectory
from unicodedata import normalize

from .pack import Pack, WordSource
from .vocabulary import CONTENT, language_tag, profile_keys, validate_wording

_DISPLAY = (*CONTENT["identity"], *CONTENT["localized"])


@dataclass(frozen=True)
class Term:
    field: str
    value: str
    method: str
    source: WordSource | None
    fallback: str = ""

    @property
    def needs_review(self) -> bool:
        return self.method in {"missing", "unconfirmed copy"}


def _comparable(text: str) -> str:
    return " ".join(normalize("NFKC", text).split()).casefold()


def _translation(pack: Pack, field: str, target: str, source: str) -> Term:
    words = pack.wording
    original = words.get(field)
    same_language = target.split("-")[0] == source.split("-")[0]
    tag = target
    while tag:
        key = f"i18n.{tag}.{field}"
        if key in words:
            value = words[key]
            origin = pack.word_sources.get(key, WordSource(pack.name))
            if origin.derived_from:
                method = "reused" if origin.derived_from == field and original == value else "generated"
            elif not same_language and original and _comparable(value) == _comparable(original):
                method = "unconfirmed copy"
            else:
                method = "declared"
            return Term(field, value, method, origin, tag if tag != target else "")
        tag = tag.rpartition("-")[0]

    # Keeping a name across languages is a client safety net. It does not
    # prove that the adapter intentionally approved that spelling.
    if same_language and original:
        return Term(field, original, "source", pack.word_sources.get(field, WordSource(pack.name)), source)
    keep = original and (field in CONTENT["identity"] or field == "user.summary" or field.startswith(("user.summary.", "user.label.")))
    return Term(field, original if keep else "", "missing", None, "source" if keep else "client")


def audit(pack: Pack, languages: Iterable[str] = ()) -> dict[str, tuple[Term, ...]]:
    """Audit all declared locales plus any requested but entirely absent ones."""
    validate_wording(pack.wording)
    tags = {language_tag(tag) for tag in languages}
    tags.update(key.split(".")[1] for key in pack.wording if key.startswith("i18n."))
    source = language_tag(pack.wording.get("locale", "en"))
    fields = (*_DISPLAY, *profile_keys(pack.wording))
    return {tag: tuple(_translation(pack, key, tag, source) for key in fields)
            for tag in sorted(tags)}


def _cell(value: str) -> str:
    # Corpus text must not introduce extra columns, links or embedded HTML.
    text = escape(value).replace("|", "&#124;")
    return "<code>" + "<br>".join(text.splitlines()) + "</code>" if text else "—"


def _table(rows: list[Term] | tuple[Term, ...]) -> list[str]:
    lines = ["| Field | Value | Method | Rule | Overrides | Derived from | Fallback |",
             "|---|---|---|---|---|---|---|"]
    for term in rows:
        owner = term.source
        cells = [term.field, term.value, term.method, owner.node if owner else "",
                 (owner.overrides or "") if owner else "",
                 (owner.derived_from or "") if owner else "", term.fallback]
        lines.append("| " + " | ".join(map(_cell, cells)) + " |")
    return lines


def write_report(pack: Pack, directory: Path, languages: Iterable[str] = ()) -> int:
    """Write a deterministic maintainer report and return the number of review items."""
    translations = audit(pack, languages)
    source = []
    for group in (*CONTENT.values(), profile_keys(pack.wording)):
        for field in group:
            if field not in pack.wording:
                continue
            owner = pack.word_sources.get(field, WordSource(pack.name))
            method = ("generated" if owner.derived_from else
                      "inherited" if owner.node != pack.name else
                      "override" if owner.overrides else "declared")
            source.append(Term(field, pack.wording[field], method, owner))
    lines = ["# Vocabulary review", "", f"Adapter {_cell(pack.name)}",
             "", "Rules in order " + " → ".join(_cell(n) for n, _ in pack.rule_layers or [(pack.name, ())]),
             "", f"## Source ({len(source)})", "", *_table(source)]
    issues = 0
    for tag, terms in translations.items():
        counts = Counter(t.method for t in terms)
        issues += sum(t.needs_review for t in terms)
        lines.extend(["", f"## {tag}", "", " · ".join(f"{k} {v}" for k, v in sorted(counts.items())),
                      "", *_table(terms)])
    lines.extend(["", f"Review items {issues}", "",
                  "Declared translations are adapter entries. Reuse requires a rule that copies the "
                  "source term. Check missing terms and unconfirmed copies with the translator. "
                  "Structural checks cannot establish translation accuracy.", ""])
    directory.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=directory) as tmp:
        staged = Path(tmp) / "WORDING.md"
        staged.write_text("\n".join(lines), encoding="utf-8")
        staged.replace(directory / staged.name)
    return issues
