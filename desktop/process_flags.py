"""Options for launching command-line tools from the desktop GUI."""

import subprocess
import sys


# CPython 3.12 otherwise falls back to fork on macOS, where Tcl's notifier can
# touch inherited Mach ports in the child before exec. Python-created file
# descriptors are non-inheritable by default.
if sys.platform == "darwin":
    NO_CONSOLE = {"close_fds": False}
elif sys.platform == "win32":
    NO_CONSOLE = {"creationflags": subprocess.CREATE_NO_WINDOW}
else:
    NO_CONSOLE = {}
