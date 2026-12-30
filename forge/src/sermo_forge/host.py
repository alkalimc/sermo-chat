"""Host settings consumed by the shared compiler."""
from pathlib import Path

from . import __version__
from .vocabulary import CONTENT, validate_profile_voice, validate_wording, vocabulary

__all__ = ["CONTENT", "validate_profile_voice", "validate_wording", "vocabulary", "pack_options", "register"]

COMMAND = "forge"
DESCRIPTION = "Turn a collaborative wiki into a retrieval-grounded character corpus."
ENV_PACK = "SERMO_PACK"
ENV_HOME = "SERMO_FORGE_HOME"
ARTIFACTS_DIR = "sermo-artifacts"
PACK_NAMESPACE = "sermo_packs"
PROJECT_URL = ""
USER_AGENT = "sermo-forge"
BUILTIN_ROOT = None
WORDING_KEYS = Path(__file__).with_name("wording_keys.txt")


def pack_options(options):
    """Apply product defaults after the last wiki layer, before freezing a Pack."""
    result = dict(options)
    result.setdefault("version", __version__)
    if options.get("wording") or options.get("host_layers"):
        result.setdefault("requires_app", ">=1.7.1-rc1")
        if "wording" in options:
            result["wording"] = vocabulary(options["wording"])
    return result


def write_reports(pack, paths):
    if pack.wording:
        from .wording_report import write_report
        write_report(pack, paths.reports)


def register(cli):
    from .product_commands import register_commands
    register_commands(cli)
