"""The generator: prompts, output schema, lexicons, and the version that names them.

The pack supplies roster instructions and source selectors. The host owns the shared
assistant instructions. A pack supplies `GENERATOR` in a `persona` module next to its
`PACK` (`packs/<name>/persona.py`); without one, the neutral English default below is
used. The default exists so the mechanism runs end to end on any pack; a real corpus
wants a generator written in its own language, for its own fiction.

`version` is derived, never typed: a digest of everything that changes what the model is
asked (prompts, schema, material budget, model, reasoning). Editing one word of a prompt
therefore gives a new version, and a resumed run cannot mistake an old output for a
current one.
"""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Mapping
from dataclasses import asdict, dataclass, field, replace
from typing import Any

from ..pack import Pack, pack_component
from .budgets import writing
from .params import Persona

#: Bump when the framework changes how prompts are assembled, which material is selected,
#: or how outputs are read: none of that is in the pack text the digest also covers.
CODE_VERSION = "6"

#: Stored roster fields, including the optionally code-derived identity.
PERSON_FIELDS = ("system_prompt", "tone_rules", "capability_line")
#: A managed assistant returns only these two fields.
HOST_FIELDS = ("in_world", "meta")

#: Placeholders a user template may use; each is replaced literally, so a template may
#: contain any other braces (a JSON example, say) without escaping.
PLACEHOLDERS = ("name", "forms", "material", "prompt_tokens", "prompt_chars",
                "capability_chars", "tone_min", "tone_max", "user_rule", "user_placeholder")


@dataclass(frozen=True)
class HostSource:
    """Where the host's own material is. The host is not a roster person, so it has no
    attribution rows; its material is found by name instead.

    `names`: speaker names of its lines in dialogue units. `titles`: exact unit titles
    (or the last breadcrumb segment of one) whose units describe it.
    """

    names: tuple[str, ...]
    titles: tuple[str, ...] = ()


@dataclass(frozen=True)
class Correction:
    """A hand-written replacement for some of one subject's generated fields.

    Applied over the reply whenever rows are written (a fresh call, a restore from the raw
    cache, or rows already in the folio), so the cache keeps what the model said and the
    correction is the pack's own, with its reason beside it. It is not part of the
    generator version: adding or editing one never invalidates a reply. The corrected
    output still goes through the gates.
    """

    #: Why the generated text is not used as it is.
    reason: str
    #: Output fields to replace, by field name; the rest of the reply is kept.
    fields: Mapping[str, Any]
    #: Replacement example lines; empty keeps the picked ones.
    lines: tuple[str, ...] = ()


@dataclass(frozen=True)
class InlineQuotes:
    """Budget for attributed fragments embedded in a draft, across all fields."""

    fragments: int
    characters: int
    slots: tuple[str, ...] = ()


@dataclass(frozen=True)
class SignedText:
    """A signed quotation or message outside the normal speech tables.

    Exactly one selector names the speaker. A passage must capture verbatim
    words. An optional owner capture further restricts the attributed person.
    Without a passage, a signed title or header attributes the whole message.
    """

    shape: str
    title: str
    header: str = ""
    passage: str = ""
    reject: str = ""
    # Written testimony may illuminate word choice without being a sample of speech.
    spoken: bool = True


@dataclass(frozen=True)
class PersonEvidence:
    """Optional source conventions specific to roster material, independent of assistants."""

    signed: tuple[SignedText, ...] = ()
    written_label: str = "Letters"
    # Only these ancillary sections are unambiguous background in this source.
    background: tuple[str, ...] = ("dossier", "quote", "char_ref", "lore")
    skip_titles: tuple[str, ...] = ()
    skip_lines: tuple[str, ...] = ()
    # Branches can have different unit IDs while sharing a single occasion.
    scene_groups: tuple[tuple[str, str], ...] = ()


@dataclass(frozen=True)
class Addressing:
    """Local relationship cues. Patterns must capture the vocative as 'name'.
    For a player title the language may allow additional positions in a line.
    """

    address: str
    user: tuple[str, ...] = ()
    suffixes: tuple[str, ...] = ()
    about: tuple[str, ...] = ()
    exclude: str = ""
    skip_headers: tuple[str, ...] = ()
    user_address: str = ""
    sentence_break: str = ""
    prefer: str = ""


@dataclass(frozen=True)
class SpeechStudy:
    """Optional first-pass evidence selection. Source metadata chooses the guidance."""

    selection: str
    single_context: str = ""
    ensemble: str = ""

    def guidance(self, *, members: tuple[str, ...], contexts: int) -> str:
        hints = (self.ensemble if members else "", self.single_context if contexts <= 1 else "")
        return "".join("\n" + hint for hint in hints if hint)


@dataclass(frozen=True)
class Generator:
    #: Human label prefixed to the derived version.
    label: str
    system: str
    user: str
    #: The host's prompts. Empty `host_system` means the host is not generated.
    host_system: str = ""
    host_user: str = ""
    host: HostSource | None = None
    #: Meta-layer vocabulary: words that must never appear outside the host's meta layer.
    #: ASCII words match on word boundaries, case-insensitively; others as substrings.
    meta_terms: tuple[str, ...] = ()
    #: Regular expressions for meta-layer phrasing a term list cannot express.
    meta_patterns: tuple[str, ...] = ()
    #: Regular expressions for capability claims and negative knowledge lists.
    prescriptive_patterns: tuple[str, ...] = ()
    #: Quotation marks (open, close) around an example of the person's own words. The
    #: prescriptive gate skips quoted spans, since "never bring that up", quoted, is
    #: something they say rather than something they are told; the meta gate does not.
    quotes: tuple[tuple[str, str], ...] = (("\u201c", "\u201d"), ('"', '"'))
    #: Section headings of the material block, keyed by material kind (see `material`).
    labels: Mapping[str, str] = field(default_factory=dict)
    #: Reclassify units by title: (from kind, regular expression matched in full against
    #: the unit title, to kind), first match wins; to kind `drop` removes the unit. The
    #: folio tells a dossier section from an archive quote only by title, and some units
    #: (an item description, a menu caption) are about something other than the person.
    title_kinds: tuple[tuple[str, str, str], ...] = ()
    #: Regular expressions matched in full against body lines and dialogue turns;
    #: matching lines are left out of the material (a stat row on an identity card, a
    #: provenance note). What the model never sees it cannot repeat.
    line_drops: tuple[str, ...] = ()
    #: Recordings containing a dialogue without reliable individual attribution.
    dialogue_voice: str = ""
    #: The prompt line about addressing the user, filled into `{user_rule}` when the corpus
    #: declares a user-name placeholder (`{user_placeholder}` is replaced by it). Material
    #: and output keep the placeholder verbatim; only runtime assembly substitutes it.
    user_rule: str = ""
    #: Ordered roster fields used to render the identity line locally.
    identity_fields: tuple[str, ...] = ()
    #: Regular expressions for other names for the user in generated text (a made-up
    #: name, a title followed by something other than the placeholder).
    user_name_patterns: tuple[str, ...] = ()
    #: Hand-written corrections by subject.
    corrections: Mapping[str, Correction] = field(default_factory=dict)
    #: Private synthesis input for the product's two-layer assistant contract.
    assistant_brief: str = ""
    # Empty for legacy generators without character budgets.
    language: str = ""
    #: Permanent voice text must not assign a recipient to future conversations.
    listener_patterns: tuple[str, ...] = ()
    #: Names for the player that disqualify a quote as a reusable voice sample.
    listener_terms: tuple[str, ...] = ()
    #: Facet values that stand for missing information in this corpus.
    identity_omissions: tuple[str, ...] = ()
    #: Optional for backwards compatibility with packs that write their own examples.
    inline_quotes: InlineQuotes | None = None
    #: Optional, separate source review. Assistant review is bound by the client.
    review: str = ""
    host_review: str = ""
    #: Opt in to complete sentence excerpts when no whole reference line is reusable.
    example_ends: str = ""
    #: Ordered full matches for a representative conversational trigger per voice form.
    #: Used only for local references. The model receives the same material.
    example_titles: tuple[str, ...] = ()
    #: Keep context such as stage directions out of reusable speech examples.
    example_drops: tuple[str, ...] = ()
    #: A labelled device can carry another speaker. Key by scene, never by global alias.
    excluded_speakers: Mapping[str, tuple[str, ...]] = field(default_factory=dict)

    evidence: PersonEvidence | None = None
    #: Optional, local selection only. Patterns with support across several
    #: scenes can replace redundant references of the same kind and form.
    example_features: tuple[str, ...] = ()
    #: Capture the direct address as group 1. Resolve against the roster.
    example_address: str = ""
    #: Additional source filters specific to the assistant's register.
    host_line_drops: tuple[str, ...] = ()
    addressing: Addressing | None = None
    # Optional source selection instead of a speculative first draft.
    study: SpeechStudy | None = None

    def __post_init__(self) -> None:
        if self.study and not (self.study.selection.strip() and self.review.strip()):
            raise ValueError("SpeechStudy requires selection and review instructions")

    def reviewer(self, host: bool) -> str:
        return self.host_review if host else self.review

    def corrected(self, subject: str, output: dict[str, Any]) -> dict[str, Any]:
        """`output` with the subject's correction laid over it."""
        fix = self.corrections.get(subject)
        return {**output, **fix.fields} if fix else output

    def corrected_lines(self, subject: str, lines: list[str]) -> list[str]:
        fix = self.corrections.get(subject)
        return list(fix.lines) if fix and fix.lines else lines

    def label_for(self, kind: str) -> str:
        if self.evidence and kind == "letter":
            return self.evidence.written_label
        return self.labels.get(kind) or DEFAULT_LABELS.get(kind, kind)

    def character_limits(self, host: bool) -> dict[str, int]:
        return writing(self.language).voice(host) if self.language else {}

    def fields(self, host: bool) -> tuple[str, ...]:
        if host and self.assistant_brief:
            return HOST_FIELDS
        return PERSON_FIELDS + (HOST_FIELDS if host else ())

    def schema(self, host: bool) -> dict[str, Any]:
        """JSON schema of one output, strict-mode compatible (every property required, no
        extras). Counts and lengths are the gates' job: not every endpoint enforces them."""
        generated = [key for key in self.fields(host)
                     if key != "capability_line" or not self.identity_fields]
        props: dict[str, Any] = {name: {"type": "string"} for name in generated}
        if "tone_rules" in generated:
            props["tone_rules"] = {"type": "array", "items": {"type": "string"}}
        return {"type": "object", "properties": props, "required": generated,
                "additionalProperties": False}

    def draft(self, host: bool, system: str, schema: dict) -> tuple[str, dict]:
        """Extend only the first pass. The public voice contract stays unchanged."""
        if host or not self.review or not self.study:
            return system, schema
        fields = {"anchors": {"type": "array", "items": {"type": "string"}}}
        return self.study.selection, {
            "type": "object", "properties": fields, "required": list(fields),
            "additionalProperties": False,
        }

    def user_line(self, placeholder: str) -> str:
        return fill(self.user_rule, {"user_placeholder": placeholder}) if placeholder else ""

    def version(self, *, model: str, reasoning: str | None, params: Persona,
                placeholder: str = "", assistant: bool = False) -> str:
        """Digest of everything that changes what the model is asked. Gate lexicons are
        left out on purpose: a resumed run re-checks stored rows against the current
        lexicons, so tightening a gate costs no regeneration for rows that still pass."""
        managed = bool(self.assistant_brief)
        if assistant and managed:
            prompts = (self.host_system, self.host_user, self.assistant_brief, repr(self.host))
            limits = {"prompt_chars": params.prompt_tokens}
        else:
            prompts = (self.system, self.user, self.user_rule)
            limits = params.prompt_values()
            if not managed:  # Older generators share one version for both paths.
                prompts += (self.host_system, self.host_user, repr(self.host))
            if self.identity_fields:
                limits.pop("capability_chars")
                limits["tone_by_context"] = 1
            else:
                limits.update(example_lines=params.example_lines, example_tokens=params.example_tokens,
                              example_min=params.example_min_tokens)
        # Only model-facing inputs invalidate a reply. Recompute local fields on reuse.
        reviews = (self.reviewer(assistant),) if managed else (self.review, self.host_review)
        if any(reviews):
            prompts += reviews
        drops = self.line_drops + (self.host_line_drops if assistant and managed else ())
        spec = (CODE_VERSION, prompts, self.character_limits(assistant), self.schema(assistant or not managed), dict(self.labels),
                self.title_kinds, drops, dict(self.excluded_speakers), placeholder, model, reasoning or "",
                limits, params.material_tokens, params.story_tokens)
        if not managed and self.host_line_drops:
            spec += (self.host_line_drops,)
        if not (assistant and managed):
            spec += (self.dialogue_voice, asdict(self.evidence) if self.evidence else None,
                     asdict(self.study) if self.study else None)
        data = json.dumps(spec, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        return f"{self.label}-{hashlib.sha256(data.encode()).hexdigest()[:12]}"


_SLOT = re.compile(r"\{(" + "|".join(PLACEHOLDERS) + r")\}")


def fill(template: str, values: Mapping[str, object]) -> str:
    """Interpolate the template once. Inserted evidence is always literal."""
    return _SLOT.sub(lambda m: str(values.get(m[1], m[0])), template)


DEFAULT_LABELS: Mapping[str, str] = {
    "card": "Identity card",
    "dossier": "Dossier",
    "quote": "Archive quotes",
    "char_ref": "Character notes",
    "voice": "Voice lines (text)",
    "letter": "Letters",
    "lore": "Encyclopaedia",
    "story": "Story lines (sample)",
}

_DEFAULT_SYSTEM = """\
You write the opening character brief for one person in an interactive fiction. The brief
is placed, unchanged, at the start of every conversation with that person; another model
reads it and speaks as them. Use only the source material you are given.

The brief covers exactly three things:
1. How they speak: tone, sentence length and rhythm, verbal habits, how they address others.
2. What they care about: loyalties, convictions, what they avoid or dislike.
3. Who they are: identity, role, affiliation, origin, as the material states them.

Never write:
- Claims about capability or talkativeness ("you are erudite", "you know everything",
  "you talk little"). How much they know and say comes from what they can actually look
  up at conversation time, not from the brief.
- Lists of what they do not know or must not mention ("you don't know X", "never bring
  up Y"). What they should not know is simply never shown to them.
- Behaviour imperatives or numbers ("start conversations", "reply in under N words").
- Anything outside their world: the words game, story, script, player, role-play, model,
  prompt, material, wiki. The person does not know they were written.
- Experiences, relations or details the material does not contain. Short beats invented;
  thin material gets a short brief, not adjectives.

About the material: every item is tagged with the page of the form it comes from, in
square brackets. Several forms are one person at different times or in different roles;
say how their speech differs between them if it does. Voice lines are text only: take
wording, address and habits from them, never anything about a voice or its trigger.
Story lines are things they said; an indented line just before one is what it answers
(another speaker, narration, or options the user could have picked, which were not
necessarily said), context only.
{user_rule}

Fields:
- system_prompt: continuous prose in the second person, at most {prompt_chars} characters.
- tone_rules: {tone_min} to {tone_max} one-sentence habits of speech: how and when each
  one shows, not a phrase to repeat. The speaking model also receives a few of their real
  lines, so do not just quote catchphrases.
- capability_line: identity and field for a roster, at most {capability_chars} characters,
  no praise.
"""

_DEFAULT_USER = """\
Person: {name}
Forms: {forms}

Material:

{material}
"""

_DEFAULT_HOST_SYSTEM = _DEFAULT_SYSTEM + """
This subject is the host: the in-world assistant the user talks to first. It has two
layers of one identity, used together. Also write:
- in_world: its role and outlook inside the fiction, in-world words only.
- meta: how it speaks when the topic is the simulation itself (that the world is
  simulated, which model answers, how much budget is left). Its voice, not a feature list.
Everything except `meta` follows the rule against words from outside the world.
"""

#: English meta-layer vocabulary for the default generator.
DEFAULT_META_TERMS = (
    "language model", "LLM", "AI model", "prompt", "system prompt", "token", "endpoint",
    "quota", "API", "context window", "simulation", "role-play", "roleplay", "player",
    "game", "script",
)

#: English capability claims and negative knowledge lists for the default generator.
DEFAULT_PRESCRIPTIVE = (
    r"\byou(?:'re| are)\s+(?:very\s+|quite\s+|extremely\s+|highly\s+)?"
    r"(?:erudite|knowledgeable|well[- ]read|all[- ]knowing|taciturn|talkative|quiet)\b",
    r"\byou\s+(?:talk|speak|say)\s+(?:very\s+)?(?:little|rarely|a lot|much)\b",
    r"\byou\s+know\s+(?:everything|a lot|all)\b",
    r"\byou\s+(?:don't|do not|never|cannot|can't)\s+(?:know|remember|recall|understand)\b",
    r"\b(?:don't|do not|never|avoid)\s+(?:mention|bring(?:ing)? up|talk(?:ing)? about|"
    r"discuss(?:ing)?|reveal(?:ing)?)\b",
)

DEFAULT = Generator(
    label="default",
    system=_DEFAULT_SYSTEM,
    user=_DEFAULT_USER,
    user_rule=("The original audience is context only. Never assume a conversation partner or "
               "write the placeholder {user_placeholder} into the persona."),
    meta_terms=DEFAULT_META_TERMS,
    prescriptive_patterns=DEFAULT_PRESCRIPTIVE,
)


def load(pack: Pack) -> Generator:
    """Bind the adapter to the configured assistant contract, including new adapters."""
    from .assistant import bind

    mod = pack_component(pack, "persona")
    gen = DEFAULT if mod is None else getattr(mod, "GENERATOR", None)
    if not isinstance(gen, Generator):
        raise TypeError(f"{mod.__name__} defines no module-level GENERATOR: Generator")
    if policy := gen.addressing:
        role = pack.wording.get("user.you")
        if role and role not in policy.user:
            gen = replace(gen, addressing=replace(policy, user=(*policy.user, role)))
    return bind(pack, gen)
