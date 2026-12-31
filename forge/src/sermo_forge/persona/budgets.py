"""Writing limits count Unicode characters. Model token budgets are independent."""
from dataclasses import dataclass


@dataclass(frozen=True)
class Writing:
    profile: int
    system_prompt: int
    tone_rules: int  # per observation
    in_world: int
    meta: int

    def voice(self, assistant: bool) -> dict[str, int]:
        if assistant:
            return {"in_world": self.in_world, "meta": self.meta}
        return {"system_prompt": self.system_prompt, "tone_rules": self.tone_rules}


def writing(tag: str) -> Writing:
    language = tag.lower().replace("_", "-").partition("-")[0]
    if language in {"zh", "ja"}:
        return Writing(140, 280, 68, 120, 80)
    return Writing(320, 620, 155, 280, 180)
