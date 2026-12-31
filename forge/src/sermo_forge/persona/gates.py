"""The three write gates. A person who fails any of them is not written.

② meta leak: meta-layer vocabulary in any generated text a non-host session will carry
  (for the host: everything but its `meta` slot). The only irreparable breach, since
  other persons' sessions must never contain the host's meta vocabulary.
⑤ structure and budget: schema complete, `system_prompt` within `persona.prompt_tokens`,
  `capability_line` within `persona.capability_chars`, `tone_rules` count within
  `persona.tone_rules`; and the user is named only by the
  corpus's placeholder: no altered placeholder, no other name (the pack's patterns).
⑥ prescriptive phrasing: capability claims and negative knowledge lists in
  `system_prompt` and `tone_rules` (the host's `in_world` too, which sits beside them),
  outside quoted examples of the person's own words.
  Those behaviours come from retrieval and visibility, and a claim that disagrees with
  what retrieval returns makes the model invent.

Gates judge; they never repair. A failure is fixed by changing the generator.
"""

from __future__ import annotations

import re
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field

from .evidence import Material
from .generator import Generator
from .params import Persona

META = "meta_leak"
STRUCTURE = "structure"
PRESCRIPTIVE = "prescriptive"


@dataclass(frozen=True)
class Finding:
    gate: str
    slot: str
    detail: str


@dataclass
class Verdict:
    findings: list[Finding] = field(default_factory=list)
    #: Token count of each budgeted slot, as measured.
    tokens: dict[str, int] = field(default_factory=dict)

    @property
    def passed(self) -> bool:
        return not self.findings

    def count(self, gate: str) -> int:
        return sum(1 for f in self.findings if f.gate == gate)

    def reasons(self) -> list[str]:
        return [f"{f.gate} [{f.slot}] {f.detail}" for f in self.findings]


def _term_pattern(term: str) -> re.Pattern[str]:
    # An ASCII word inside a longer ASCII word is a different word ("API" in "RAPID");
    # other scripts have no word boundary to lean on.
    if term.isascii():
        return re.compile(rf"(?<![A-Za-z0-9]){re.escape(term)}(?![A-Za-z0-9])", re.IGNORECASE)
    return re.compile(re.escape(term))


class Lexicons:
    """The generator's lexicons, compiled once per run."""

    def __init__(self, gen: Generator, placeholder: str = "") -> None:
        self.meta = [(t, _term_pattern(t)) for t in gen.meta_terms]
        self.meta += [(p, re.compile(p)) for p in gen.meta_patterns]
        self.prescriptive = [(p, re.compile(p, re.IGNORECASE)) for p in gen.prescriptive_patterns]
        self.quoted = [re.compile(f"{re.escape(o)}([^{re.escape(c)}\n]*){re.escape(c)}")
                       for o, c in gen.quotes]
        self.placeholder = placeholder
        titles = "|".join(re.escape(t) for t in gen.listener_terms if t)
        self.listener = [(p, re.compile(p.replace("{listener}", f"(?:{titles})"), re.IGNORECASE))
                         for p in gen.listener_patterns if titles or "{listener}" not in p]
        self.user_names = [(p, re.compile(p)) for p in gen.user_name_patterns]
        # The placeholder's word outside a whole placeholder, in any case, means the model
        # rewrote the token, which assembly then cannot substitute. A corpus's placeholder
        # word is not ordinary prose, so this does not fire on text that merely uses it.
        inner = re.sub(r"^\W+|\W+$", "", placeholder)
        self.bare = (re.compile(re.escape(inner), re.IGNORECASE)
                     if inner and inner != placeholder else None)

    def user_name_hits(self, text: str) -> list[str]:
        hits = self._hits(text, self.user_names)
        if self.bare is not None:
            rest = text.replace(self.placeholder, "")
            hits += [f"altered placeholder near {rest[max(m.start() - 2, 0):m.end() + 2]!r}"
                     for m in self.bare.finditer(rest)]
        return hits

    @staticmethod
    def _hits(text: str, patterns: Iterable[tuple[str, re.Pattern[str]]]) -> list[str]:
        return [m.group(0) for _name, rx in patterns for m in rx.finditer(text)]

    def listener_hits(self, text: str) -> list[str]:
        return self._hits(text, self.listener)

    def meta_hits(self, text: str) -> list[str]:
        return self._hits(text, self.meta)

    def prescriptive_hits(self, text: str) -> list[str]:
        for rx in self.quoted:
            text = rx.sub(" ", text)
        return self._hits(text, self.prescriptive)


def texts(output: dict, slot: str) -> list[str]:
    value = output.get(slot)
    if isinstance(value, list):
        return [v for v in value if isinstance(v, str)]
    return [value] if isinstance(value, str) else []


def _check_quotes(output: dict, gen: Generator, lex: Lexicons, material: Material | None,
                  verdict: Verdict) -> None:
    """A short, literal turn of phrase may illustrate an observation, never a script."""
    budget = gen.inline_quotes
    if budget is None:
        return
    fragments = []
    for slot in ("system_prompt", "tone_rules", "in_world", "meta"):
        for text in texts(output, slot):
            spans = [q for rx in lex.quoted for q in rx.findall(text)]
            fragments.extend((slot, q, len(spans) > 1) for q in spans)
    if (len(fragments) > budget.fragments
            or sum(len(q) for _, q, _ in fragments) > budget.characters):
        verdict.findings.append(Finding(STRUCTURE, "*", "inline quote budget exceeded"))
        return
    # Two variants together must recur independently. A pair of once-only replies
    # in the same sentence is easily mistaken for a script.
    def own_words(line: str, fragment: str) -> bool:
        # Do not borrow speech that the speaker is quoting from somebody else.
        if fragment not in line:
            return False
        for rx in lex.quoted:
            line = rx.sub(" ", line)
        return fragment in line

    for slot, q, grouped in fragments:
        examples = (line for line in material.speech() if own_words(line, q)
                    and not any(re.fullmatch(rx, line) for rx in gen.example_drops)) if material else iter(())
        first = next(examples, None)
        if ((budget.slots and slot not in budget.slots) or not q.strip() or any(t in q for t in gen.listener_terms)
                or not first or (grouped and not any(line != first for line in examples))):
            verdict.findings.append(Finding(STRUCTURE, slot, "not a reusable attributed quotation"))


def check(output: dict, *, host: bool, gen: Generator, lex: Lexicons, p: Persona,
          count: Callable[[str], int], material: Material | None = None) -> Verdict:
    v = Verdict()
    add = v.findings.append

    # ⑤ schema first: the other gates read the fields it vouches for.
    for name in gen.fields(host):
        value = output.get(name)
        if name == "tone_rules":
            ok = isinstance(value, list) and all(isinstance(r, str) and r.strip() for r in value)
        else:
            ok = isinstance(value, str) and bool(value.strip())
        if not ok:
            add(Finding(STRUCTURE, name, "missing, empty or of the wrong type"))
    extra = sorted(set(output) - set(gen.fields(host)))
    if extra:
        add(Finding(STRUCTURE, "*", f"unexpected field(s): {', '.join(extra)}"))

    for name, limit in gen.character_limits(host).items():
        for text in texts(output, name):
            if len(text) > limit:
                add(Finding(STRUCTURE, name, f"{len(text)} characters > {limit}"))

    budgeted = ("system_prompt", "in_world", "meta") if host else ("system_prompt",)
    for name in budgeted:
        text = output.get(name)
        if isinstance(text, str):
            v.tokens[name] = n = count(text)
            if n > p.prompt_tokens:
                add(Finding(STRUCTURE, name, f"{n} tokens > persona.prompt_tokens "
                                             f"{p.prompt_tokens}"))
    cap = output.get("capability_line")
    if isinstance(cap, str) and len(cap.strip()) > p.capability_chars:
        add(Finding(STRUCTURE, "capability_line",
                    f"{len(cap.strip())} chars > persona.capability_chars {p.capability_chars}"))
    rules = output.get("tone_rules")
    lo, hi = p.tone_rules
    if isinstance(rules, list) and not lo <= len(rules) <= hi:
        add(Finding(STRUCTURE, "tone_rules",
                    f"{len(rules)} rules, outside persona.tone_rules {lo}-{hi}"))

    if gen.listener_patterns and isinstance(rules, list) and all(isinstance(r, str) for r in rules):
        if len({" ".join(r.split()).casefold() for r in rules}) != len(rules):
            add(Finding(STRUCTURE, "tone_rules", "duplicate observations"))
        if sum(count(r) for r in rules) > p.prompt_tokens:
            add(Finding(STRUCTURE, "tone_rules", "combined rules exceed persona.prompt_tokens"))

    if host and gen.assistant_brief:
        layers = [output.get(key) for key in ("in_world", "meta")]
        if (all(isinstance(v, str) for v in layers)
                and len({"".join(v.split()).casefold() for v in layers}) == 1):
            add(Finding(STRUCTURE, "meta", "private layer repeats public voice"))

    # Managed descriptions are reused across private and group sessions.
    _check_quotes(output, gen, lex, material, v)
    for name in gen.fields(host):
        for text in texts(output, name):
            if name != "capability_line" and (gen.assistant_brief or lex.listener):
                if any(t and t in text for t in ("{host}", "{user}", lex.placeholder)):
                    add(Finding(STRUCTURE, name, "conversation placeholders belong to the session"))
                for hit in lex.listener_hits(text):
                    add(Finding(PRESCRIPTIVE, name, f"fixed conversation partner {hit!r}"))
            for hit in lex.user_name_hits(text):
                add(Finding(STRUCTURE, name, f"names the user other than by the placeholder: "
                                             f"{hit}"))

    # The managed assistant's private layer is voice too. Only legacy packs
    # used it for software instructions.
    for name in gen.fields(host):
        if name == "meta" and not gen.assistant_brief:
            continue
        for text in texts(output, name):
            for hit in lex.meta_hits(text):
                add(Finding(META, name, f"meta-layer term {hit!r}"))

    # ⑥ the prompt proper: what the speaking model is told it is.
    for name in gen.fields(host):
        if name == "capability_line" or (name == "meta" and not gen.assistant_brief):
            continue
        for text in texts(output, name):
            for hit in lex.prescriptive_hits(text):
                add(Finding(PRESCRIPTIVE, name, f"prescriptive phrasing {hit!r}"))
    return v
