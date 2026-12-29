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


def validate_wording(words):
    for key, value in words.items():
        if not isinstance(key, str) or not isinstance(value, str) or not value.strip():
            raise ValueError(f"Invalid corpus wording: {key}")
        field = key
        if key.startswith("i18n."):
            _, tag, field = key.split(".", 2)
            if tag != language_tag(tag) or field not in _TRANSLATABLE:
                raise ValueError(f"Unsupported localized field: {key}")
        if field not in _FIELDS:
            raise ValueError(f"Unsupported corpus wording: {key}")
        if field == "locale":
            language_tag(value)
        variables = set(re.findall(r"\{(\w+)\}", value))
        required = _REQUIRED.get(field, set())
        if (not required <= variables <= required | _OPTIONAL.get(field, set())
                or re.search(r"[{}]", re.sub(r"\{\w+\}", "", value))):
            raise ValueError(f"Invalid template slots: {key}")


def vocabulary(words: Mapping[str, str], translations: Mapping[str, Mapping[str, str]] | None = None):
    """Flatten optional localized terms, preserving source terms independently of the interface."""
    combined = dict(words)
    for tag, terms in (translations or {}).items():
        for field, value in terms.items():
            key = f"i18n.{language_tag(tag)}.{field}"
            if key in combined:
                raise ValueError(f"Duplicate localized field: {key}")
            combined[key] = value
    validate_wording(combined)
    # The adapter family owns inflection and address conventions. A leaf
    # can be processed before its parent's source locale has been merged.
    return combined
