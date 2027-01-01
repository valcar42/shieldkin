"""(r1064) Python runs this at the start of every step of prepare_data.py (it puts this folder on their PYTHONPATH; nothing else does).

On Windows a file opened for text gets "\\r\\n" line ends, so every file the readers write would differ from the ones the server was proved
on. Here a file opened for text writing with no `newline` of its own gets "\\n" on every system. On Linux and the Mac that is what it
gets anyway. (The other half, UTF-8 whatever the system's own code page, is PYTHONUTF8=1 beside it.)
"""
import builtins, io

_open = io.open


def open_lf(file, mode="r", buffering=-1, encoding=None, errors=None, newline=None, closefd=True, opener=None):
    if newline is None and "b" not in mode and any(c in mode for c in "wax+"):
        newline = "\n"
    return _open(file, mode, buffering, encoding, errors, newline, closefd, opener)


builtins.open = io.open = open_lf  # (pathlib's write_text and open go through io.open)
