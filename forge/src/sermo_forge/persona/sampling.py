"""Bounded evidence selection shared by people and assistants."""

import re
from dataclasses import replace

from .evidence import KINDS, Counter, Example, Item, Line, Material
from .generator import Generator
from .params import Persona


def _van_der_corput(n: int) -> float:
    """The n-th term of the base-2 low-discrepancy sequence (0.5, 0.25, 0.75, 0.125, ...):
    any prefix of it is spread evenly over [0, 1), so a pick order built from it stays
    spread however many lines are finally taken."""
    x, denom = 0.0, 1.0
    n += 1
    while n:
        denom *= 2
        x += (n & 1) / denom
        n >>= 1
    return x


def select_examples(cands: list[Example], scenes: list[str], rank: dict[str, int],
                    p: Persona, drops: list[re.Pattern[str]], *,
                    exclude: tuple[str, ...] = (),
                    prefer: tuple[re.Pattern[str], ...] = (),
                    features: tuple[re.Pattern[str], ...] = ()) -> list[Example]:
    """About `persona.example_lines` of the person's own lines, chosen without the model.

    Candidates are in corpus order, `scenes[i]` being the title of the unit of `cands[i]`.
    Lines that are too short (an interjection) or too long, or that the generator's line
    drops match (a prompt rather than speech), are out; so is a second line from one
    scene or trigger, since those are near-duplicates. The rest are grouped by form, then
    kind, and taken round-robin, each group in an evenly spread order, until the count or
    `persona.example_tokens` is reached. A line that does not fit the budget is skipped.
    """
    longest = p.example_tokens // 4
    groups: dict[tuple[int, str], list[Example]] = {}
    preferred: dict[str, list[tuple[int, Example]]] = {}
    seen: set[tuple[str, str, str]] = set()
    texts = set()
    alternatives: list[tuple[Example, str]] = []
    for ex, scene in zip(cands, scenes, strict=True):
        if not p.example_min_tokens <= ex.tokens <= longest:
            continue
        if any(term in ex.text for term in exclude) or any(rx.fullmatch(ex.text) for rx in drops):
            continue
        key = (ex.form_page, ex.kind, scene)
        if ex.text in texts:
            continue
        if features:
            alternatives.append((ex, scene))
        if key in seen:
            continue
        seen.add(key)
        texts.add(ex.text)
        groups.setdefault((rank.get(ex.form_page, len(rank)), ex.kind), []).append(ex)
        if prefer and ex.kind == "voice":
            for priority, pattern in enumerate(prefer):
                if pattern.fullmatch(scene):
                    preferred.setdefault(ex.form_page, []).append((priority, ex))
                    break
    order = sorted(groups, key=lambda g: (g[0], g[1] != "voice"))
    picked: list[Example] = []
    used: dict[tuple[int, str], set[int]] = {g: set() for g in order}
    budget = p.example_tokens
    step = 0
    while len(picked) < p.example_lines and step < 64:
        for g in order:
            rows = groups[g]
            idx = int(_van_der_corput(step) * len(rows))
            if idx in used[g] or len(picked) >= p.example_lines:
                continue
            used[g].add(idx)
            if rows[idx].tokens <= budget:
                picked.append(rows[idx])
                budget -= rows[idx].tokens
        step += 1
    # Protect conversational recordings, keeping other forms and story
    # coverage. A second trigger can displace a second stock recording.
    protected: set[Example] = set()
    for form, choices in preferred.items():
        voices = [i for i, e in enumerate(picked) if e.form_page == form and e.kind == "voice"]
        # Give no more than half the recording slots to preferred triggers.
        slots = min(2, (len(voices) + 1) // 2)
        for _, example in sorted(choices, key=lambda item: (item[0], item[1].tokens)):
            if not voices:
                break
            index = (picked.index(example) if example in picked
                     else max(voices, key=lambda i: picked[i].tokens))
            cost = example.tokens - picked[index].tokens
            if cost <= budget:
                picked[index] = example
                budget -= cost
                voices.remove(index)
                protected.add(example)
                slots -= 1
                if not slots:
                    break
    if features and len(picked) >= 4:
        _diversify(picked, alternatives, features, protected, budget)
    pos = {id(ex): i for i, ex in enumerate(cands)}
    return sorted(picked, key=lambda e: (rank.get(e.form_page, len(rank)), e.kind != "voice",
                                         pos[id(e)]))


def _diversify(picked: list[Example], alternatives: list[tuple[Example, str]],
               features: tuple[re.Pattern[str], ...], preferred: set[Example], room: int) -> None:
    """Cover recurring registers without teaching isolated mannerisms.

    Keep at least three quarters of the spread sample. Swap within a form
    and source kind, protecting the preferred trigger and existing coverage.
    """
    if len(alternatives) <= len(picked):
        return
    scenes = {ex: (ex.form_page, ex.kind, scene) for ex, scene in alternatives}
    marks = {ex: frozenset(i for i, rx in enumerate(features) if rx.search(ex.text)) for ex in scenes}
    # A short reply can show how someone receives a remark. Require the
    # same support across scenes as any other marker, and retain the floor.
    for ex in scenes:
        if ex.reply and ex.tokens <= 24:
            marks[ex] |= {len(features)}
    support = [set() for _ in range(len(features) + 1)]
    for ex, found in marks.items():
        for i in found:
            support[i].add(scenes[ex])
    supported = {i for i, sources in enumerate(support) if len(sources) >= 3}
    for _ in range(len(picked) // 4):
        observed = set().union(*(marks[ex] for ex in picked))
        missing = supported - observed
        if not missing:
            break
        occupied = {scenes[ex] for ex in picked}
        used = {ex.text for ex in picked}
        best = None
        for i, old in enumerate(picked):
            if old in preferred:
                continue
            keep = (marks[old] & supported).difference(*(marks[ex] for ex in picked if ex != old))
            for ex, found in marks.items():
                if (ex.form_page != old.form_page or ex.kind != old.kind or ex.text in used
                        or ex.tokens > room + old.tokens or not keep <= found
                        or (scenes[ex] in occupied and scenes[old] != scenes[ex])):
                    continue
                gain = len(found & missing)
                # Prefer a complete conversational turn to a long monologue.
                score = (gain, ex.reply, -abs(ex.tokens - 16), old.tokens)
                if gain and (best is None or score > best[0]):
                    best = score, i, ex
        if not best:
            break
        _, index, replacement = best
        room += picked[index].tokens - replacement.tokens
        picked[index] = replacement


def _exchanges(lines: list[Line], sep: str, room: int) -> set[int]:
    """Save consecutive replies to one interlocutor without joining separate branches."""
    picked: set[int] = set()
    if not sep or room <= 0:
        return picked
    # Prefer compact exchanges. Spread the reservation over independent scenes.
    pairs: list[tuple[int, int]] = []
    for i in range(1, len(lines)):
        a, b = lines[i - 1], lines[i]
        if (a.form_page != b.form_page or not b.follows(a) or not a.before or not b.before
                or a.position < 2 or b.position != a.position + 2):
            continue
        first, marker, _ = a.before.partition(sep)
        if first and marker and b.before.startswith(first + sep):
            pairs.append((a.tokens + b.tokens, i))
    # Give each scene a chance before extending another exchange in it.
    pairs.sort()
    used = set()
    for extend in (False, True):
        for _, i in pairs:
            scene = lines[i].occasion
            if (scene in used) != extend:
                continue
            extra = {i - 1, i} - picked
            cost = sum(lines[j].tokens for j in extra)
            if cost <= room:
                picked.update(extra)
                used.add(scene)
                room -= cost
    return picked


def _sample(lines: list[Line], budget: int, sep: str) -> list[Line]:
    """Spread picks across the whole story. An oversized first line cannot block later ones."""
    if budget <= 0:
        return []
    if sum(line.tokens for line in lines) <= budget:
        return lines
    # A low-discrepancy prefix covers the whole range in a single bounded pass.
    # Use a power of two so each candidate is considered exactly once.
    width = 1 << (len(lines) - 1).bit_length()
    picked = _exchanges(lines, sep, budget // 4)
    budget -= sum(lines[i].tokens for i in picked)
    for step in range(width):
        index = int(_van_der_corput(step) * width)
        if index < len(lines) and index not in picked and lines[index].tokens <= budget:
            picked.add(index)
            budget -= lines[index].tokens
            if not budget:
                break
    return [lines[i] for i in sorted(picked)]


def _top_up(mat: Material, story: list[Line], limit: int,
            gen: Generator, count: Counter, sep: str) -> int:
    """Reclaim slack with whole lines, charging a joined rendering at most once more."""
    used = count(mat.render(gen, sep))
    room = limit - used
    selected = {id(line) for line in mat.story}
    fragment = Material(mat.subject, mat.display, mat.forms)
    for line in story:
        if room <= 0:
            break
        if id(line) in selected or line.tokens > room:
            continue
        fragment.story = [line]
        cost = count("\n\n" + fragment.render(gen, sep))
        if cost <= room:
            selected.add(id(line))
            room -= cost
    if len(selected) == len(mat.story) and room > 0:
        # A first standalone excerpt pays for two headings. A neighbouring
        # reply often needs neither. Try one exact join, even in tiny windows.
        neighbour = next((line for line in story if id(line) not in selected
                          and line.tokens <= room), None)
        if neighbour is not None:
            selected.add(id(neighbour))
    if len(selected) > len(mat.story):
        previous = mat.story
        mat.story = [line for line in story if id(line) in selected]
        attempt = count(mat.render(gen, sep))
        if attempt <= limit:
            return attempt
        mat.story = previous
    return used


def budget(mat: Material, items: list[Item], story: list[Line], p: Persona,
           gen: Generator, count: Counter, sep: str, brief: Item | None = None) -> None:
    """Charge headings, speaker labels and context. Verify the joined text for BPE counters."""
    limit = p.material_tokens
    if brief:
        mat.items.append(brief)
    mat.story_found = len(story)
    # The usual long-context case fits everything. Count a single complete rendering.
    if p.story_tokens >= limit and sum(line.tokens for line in story) <= limit:
        mat.story = story
        mat.items.extend(sorted(items, key=lambda i: KINDS.index(i.kind)))
        used = count(mat.render(gen, sep))
        if used <= limit:
            mat.rendered_tokens = used
            return
        mat.items = [brief] if brief else []
        mat.story = []

    def fill(kinds: tuple[str, ...], room: int) -> None:
        for kind in kinds:
            first = not (brief and brief.kind == kind)
            for item in items:
                if item.kind != kind:
                    continue
                prefix = "\n\n" if mat.items or mat.story else ""
                if first:
                    prefix += f"## {gen.label_for(kind)}\n"
                cost = count(prefix + item.render(sep)) if item.tokens <= room else item.tokens
                if cost <= room:
                    mat.items.append(replace(item, tokens=cost))
                    room -= cost
                    first = False
                else:
                    mat.dropped[kind] = mat.dropped.get(kind, 0) + 1

    reserved = count(mat.render(gen, sep)) if brief else 0
    if reserved > limit:
        raise ValueError("Assistant brief exceeds persona.material_tokens")
    priority = ("card", "voice") if gen.identity_fields else ()
    if priority:
        # Full voice records outrank the sampled story in a managed voice profile.
        fill(priority, limit - reserved)
        reserved = count(mat.render(gen, sep))

    # For the longest histories, keep room for first-party profile material
    # explaining motivations. A sampled dialogue should not crowd it all out.
    biography = 0
    if priority and p.story_tokens >= limit:
        biography = min(limit // 6, sum(i.tokens + len(i.form_page) + 8 for i in items
                                        if i.kind == "dossier"))
    story_limit = min(p.story_tokens, max(0, limit - reserved - biography))
    capacity = story_limit
    mat.story = _sample(story, capacity, sep)
    used = count(mat.render(gen, sep)) if mat.story else reserved
    while mat.story and used - reserved > story_limit:
        # Resample by proportion instead of dropping only the end of the story.
        capacity = min(capacity * 99 // 100, capacity * story_limit // (used - reserved))
        mat.story = _sample(story, capacity, sep)
        used = count(mat.render(gen, sep))
    if not mat.story and story_limit:
        # A single huge scene title must not crowd out all short, useful replies.
        fragment = Material(mat.subject, mat.display, mat.forms)
        separator = "\n\n" if mat.items else ""
        for candidate in story:
            if candidate.tokens > story_limit:
                continue
            fragment.story = [candidate]
            if count(separator + fragment.render(gen, sep)) > story_limit:
                continue
            mat.story = [candidate]
            attempt = count(mat.render(gen, sep))
            if attempt - reserved <= story_limit:
                used = attempt
                break
            mat.story = []
    remaining = tuple(k for k in KINDS if k not in priority)
    if priority and p.story_tokens >= limit and len(mat.story) < len(story):
        # Reclaim unused biography space and heading-estimation slack before
        # admitting lower-priority commentary. Never expand an explicit story cap.
        fill(("letter", "dossier"), limit - used)
        remaining = tuple(k for k in remaining if k not in ("letter", "dossier"))
        used = _top_up(mat, story, limit, gen, count, sep)
    if len(mat.story) < len(story):
        mat.dropped["story"] = len(story) - len(mat.story)
    fill(remaining, limit - used)
    mat.rendered_tokens = count(mat.render(gen, sep))
    while mat.rendered_tokens > limit:
        item = mat.items.pop()
        mat.dropped[item.kind] = mat.dropped.get(item.kind, 0) + 1
        mat.rendered_tokens = count(mat.render(gen, sep))
