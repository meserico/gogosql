"""Terminal styling shared by the support scripts (gogosql-cmd.py, scripts/integration-tests.py).

ANSI escapes are written only to a terminal that shows them: the stream is a TTY, NO_COLOR
(https://no-color.org) is unset, and on Windows only inside a console known to read them
(Windows Terminal). Redirected output (CI logs, files) stays plain.
"""
from __future__ import annotations

import os
from typing import TextIO


def use_colour(stream: TextIO) -> bool:
    if "NO_COLOR" in os.environ:
        return False
    try:
        if not stream.isatty():
            return False
    except (AttributeError, ValueError):
        return False
    return os.name != "nt" or "WT_SESSION" in os.environ


def style(text: str, code: str, stream: TextIO) -> str:
    """`text` wrapped in the SGR `code` (for example "1;34") when `stream` shows colour."""
    return f"\033[{code}m{text}\033[0m" if use_colour(stream) else text
