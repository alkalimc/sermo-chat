"""Generate personas at maintenance time for the folio's `prompts` table.

The application assembles saved personas and never generates them. Each eligible
roster member and the optional in-world assistant follow the same pipeline.

    material (every form, each item tagged with its form page)
      -> roster prompt or the shared assistant prompt
      -> the `persona` endpoint role, structured output
      -> gates: meta-layer leak, structure and budget, prescriptive phrasing
      -> `prompts` rows, only for a person who passes every gate

What goes into a persona is deliberately narrow: how the person speaks, what they care
about, what they say when unsure, and who they are. Anything the runtime produces from
structure (what they know, how much they find, whether they come to you) must stay out,
and the prescriptive-phrasing gate is what enforces it.
"""

from .generator import Addressing, Correction, Generator, PersonEvidence, SignedText
from .params import Persona

__all__ = ["Addressing", "Correction", "Generator", "PersonEvidence", "Persona", "SignedText"]
