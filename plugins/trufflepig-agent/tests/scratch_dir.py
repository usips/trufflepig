"""Disk-backed test scratch directories under `<repo>/target/t`."""
from pathlib import Path
import tempfile

SCRATCH_ROOT = Path(__file__).resolve().parents[3] / "target/t"


def scratch_dir(prefix: str) -> tempfile.TemporaryDirectory:
    SCRATCH_ROOT.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(prefix=prefix, dir=SCRATCH_ROOT)
