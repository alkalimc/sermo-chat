"""Build the content vocabulary shared by full builds, refreshes and previews.

Only source facts belong here. Software translations and model/tool policies
stay in the reader. Explicit entries take precedence over derived defaults.
"""
import json
import re
from collections.abc import Mapping
from pathlib import Path

CONTENT = json.loads(Path(__file__).with_name("content.json").read_text(encoding="utf-8"))
_FIELDS = frozenset(k for keys in CONTENT.values() for k in keys)
_TRANSLATABLE = frozenset(CONTENT["identity"] + CONTENT["localized"])
_TAG = re.compile(r"[a-z]{2,8}(?:-[a-z0-9]{1,8})*")
_REQUIRED = {"user.title": {"name"}, "clock.in_world": {"year", "month", "day", "time"}}
_OPTIONAL = {"host.greeting": {"user", "host"}, "host.manner": {"user", "host"}}


def language_tag(value):
    if isinstance(value, str) and _TAG.fullmatch(tag := value.lower().replace("_", "-")):
        return tag
    raise ValueError("Invalid language tag")


_PROFILE = re.compile(r"user\.(summary|label)\.([\w-]{1,48})")


def profile_keys(words):
    return sorted(key for key in words if _PROFILE.fullmatch(key))


def validate_profile_voice(words, source):
    """Catch clear first/second-person presets. Never applied to custom player input."""
    for key, text in words.items():
        tag, field = (key.split(".", 2)[1:] if key.startswith("i18n.") else (source, key))
        if field == "user.summary" or field.startswith("user.summary."):
            lang = language_tag(tag).split("-")[0]
            if ((lang == "zh" and re.search(r"(?<!迷)[你您]|(?<!自)我(?!方)", text))
                    or (lang == "en" and re.search(r"\b(?:I|me|my|we|our|us|you|your)\b", text, re.I))):
                raise ValueError(f"Expected third person in {key}")


def validate_wording(words, *, complete=True):
    for key, value in words.items():
        if not isinstance(key, str) or not isinstance(value, str) or not value.strip():
            raise ValueError(f"Invalid corpus wording: {key}")
        field = key
        if key.startswith("i18n."):
            _, tag, field = key.split(".", 2)
            if tag != language_tag(tag) or field not in _TRANSLATABLE and not _PROFILE.fullmatch(field):
                raise ValueError(f"Unsupported localized field: {key}")
        if variant := _PROFILE.fullmatch(field):
            kind, identity = variant.groups()
            if complete and (field not in words or f"user.summary.{identity}" not in words):
                raise ValueError(f"Undeclared player identity: {key}")
            if kind == "label":
                if len(value) > 64 or not value.isprintable():
                    raise ValueError(f"Invalid player label: {key}")
                field = "user.you"
            else:
                field = "user.summary"
        if field == "user.default" and (not _PROFILE.fullmatch(f"user.summary.{value}")
                                        or complete and f"user.summary.{value}" not in words):
            raise ValueError("Default player identity must name a declared profile")
        if field == "user.summary" and (len(value) > 320 or sum(c.isalnum() for c in value) < 4
                                        or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in value)):
            raise ValueError(f"Invalid player biography: {key}")
        if field not in _FIELDS:
            raise ValueError(f"Unsupported corpus wording: {key}")
        if field == "locale":
            language_tag(value)
        variables = set(re.findall(r"\{(\w+)\}", value))
        required = _REQUIRED.get(field, set())
        if (not required <= variables <= required | _OPTIONAL.get(field, set())
                or re.search(r"[{}]", re.sub(r"\{\w+\}", "", value))):
            raise ValueError(f"Invalid template slots: {key}")


def vocabulary(words: Mapping[str, str], translations: Mapping[str, Mapping[str, str]] | None = None,
               *, partial=False):
    """Flatten optional localized terms, preserving source terms independently of the interface."""
    combined = dict(words)
    for tag, terms in (translations or {}).items():
        for field, value in terms.items():
            key = f"i18n.{language_tag(tag)}.{field}"
            if key in combined:
                raise ValueError(f"Duplicate localized field: {key}")
            combined[key] = value
    validate_wording(combined, complete=not partial)
    # The adapter family owns inflection and address conventions. A leaf
    # can be processed before its parent's source locale has been merged.
    return combined
