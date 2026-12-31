"""Source records, reference examples and their single model-facing layout."""

from __future__ import annotations

import math
import unicodedata
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field

from .generator import Generator

#: Fill order: what says most about how a person speaks and who they are comes first.
KINDS = ("card", "voice", "letter", "dossier", "quote", "char_ref", "lore")
Counter = Callable[[str], int]


def estimate_tokens(text: str) -> int:
    """Token estimate when the pack's reference tokenizer is unavailable.

    One token per wide (East Asian full-width) character, one per four other characters.
    Subword tokenizers spend at most about one token on a wide character and about four
    characters of Latin text per token, so this errs on the long side, which is the safe
    side for a budget gate.
    """
    wide = sum(1 for ch in text if unicodedata.east_asian_width(ch) in ("W", "F"))
    return wide + math.ceil((len(text) - wide) / 4)


@dataclass(frozen=True)
class Item:
    kind: str
    form_page: str
    title: str
    text: str
    tokens: int
    #: Id of the folio unit the text comes from.
    unit: str = ""

    def render(self, sep: str) -> str:
        head = f"[{self.form_page}] " + (f"{self.title}{sep}" if self.title else "")
        return head + self.text


@dataclass(frozen=True)
class Line:
    form_page: str
    scene: str
    text: str
    #: Tokens of `text` and `before` together: both are sent.
    tokens: int
    #: The line just before it in the unit, when it is not their own: what the line
    #: answers (another speaker, narration, a caption, a branch option). A bare line of
    #: dialogue says little about how someone speaks until you see what it replies to.
    before: str = ""
    unit: str = ""
    group: str = ""
    # Raw line number inside this unit, before filtering or deduplication.
    position: int = 0

    def follows(self, previous: Line) -> bool:
        return bool(self.unit and self.unit == previous.unit and previous.position
                    and self.position == previous.position + 1 + bool(self.before))

    @property
    def occasion(self) -> str:
        return self.group or self.scene or self.unit


@dataclass(frozen=True)
class Example:
    """One of the person's own lines picked as a tone reference."""

    form_page: str
    kind: str  # "voice" or "story"
    text: str
    tokens: int
    unit: str
    reply: bool = False


@dataclass
class Material:
    subject: str
    display: str
    forms: list[str]
    items: list[Item] = field(default_factory=list)
    story: list[Line] = field(default_factory=list)
    #: Items and lines left out for budget, per kind.
    dropped: dict[str, int] = field(default_factory=dict)
    #: Story lines found before sampling.
    story_found: int = 0
    #: Ids of every unit that yielded an item or a line before the budget, sent or not.
    attributed: set[str] = field(default_factory=set)
    #: The person's own lines kept as tone references; stored beside the generated slots,
    #: not sent to the generator.
    examples: list[Example] = field(default_factory=list)
    rendered_tokens: int | None = None
    #: Labels suppressed in an otherwise shared dialogue unit, keyed by content id.
    omitted: dict[str, list[str]] = field(default_factory=dict)
    #: Count before budgeting. Losing the last voice differs from clipping a long line.
    speech_units: int | None = None
    #: Excerpt ranges matter when aliases change inside a surviving shared unit.
    signed: dict[str, list[str]] = field(default_factory=dict)

    #: JSON pointers to past exchanges. Never sent to the synthesis model.
    relations: str = ""
    members: tuple[str, ...] = ()
    # Before sampling, so cache auditing and restoration see the same boundary.
    single_context_source: bool = False

    @property
    def empty(self) -> bool:
        return not self.items and not self.story

    def speech(self) -> Iterator[str]:
        """Only attributed speech in the request, never headings or adjacent lines."""
        yield from (i.text for i in self.items if i.kind == "voice")
        yield from (s.text for s in self.story)

    @property
    def speech_count(self) -> int:
        return len(set(self.speech()))

    @property
    def speech_contexts(self) -> int:
        """Several turns in the same scene provide only one occasion."""
        voices = {i.unit or i.title or i.text for i in self.items if i.kind == "voice"}
        scenes = {s.occasion for s in self.story}
        return len(voices) + len(scenes)

    @property
    def tokens(self) -> int:
        if self.rendered_tokens is not None:
            return self.rendered_tokens
        return sum(i.tokens for i in self.items) + sum(s.tokens for s in self.story)

    @property
    def prompt_units(self) -> set[str]:
        """Changing a local example alone never requires another model call."""
        return {i.unit for i in self.items if i.unit} | {s.unit for s in self.story if s.unit}

    @property
    def sent(self) -> set[str]:
        """All units used for this persona, including locally assembled examples."""
        return self.prompt_units | {e.unit for e in self.examples}

    def counts(self) -> dict[str, int]:
        out: dict[str, int] = {}
        for i in self.items:
            out[i.kind] = out.get(i.kind, 0) + 1
        if self.story:
            out["story"] = len(self.story)
        return out

    def render(self, gen: Generator, sep: str) -> str:
        """The material block as the generator sees it: one section per kind, one item
        per line group, each prefixed with its form page in brackets."""
        blocks: list[str] = []
        for kind in KINDS:
            rows = [i for i in self.items if i.kind == kind]
            if not rows:
                continue
            body = "\n\n".join(i.render(sep) for i in rows)
            blocks.append(f"## {gen.label_for(kind)}\n{body}")
        if self.story:
            body, scene = [], None
            previous = None
            for s in self.story:
                if s.scene != scene:
                    scene = s.scene
                    body.append(f"### {s.group} / {scene}" if s.group else f"### {scene}")
                elif previous and s.position and not s.follows(previous):
                    body.append("")  # Separate excerpts with omitted intervening dialogue.
                previous = s
                if s.before:
                    body.append(f"  {s.before}")
                body.append(f"[{s.form_page}] {s.text}")
            blocks.append(f"## {gen.label_for('story')}\n" + "\n".join(body))
        return "\n\n".join(blocks)
