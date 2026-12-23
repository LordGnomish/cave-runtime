"""crate_dirs.py — where the crates of the workspace are.

A crate sits in an area folder (`crates/<area>/<crate>`) or, as before the
workspace was grouped, directly below `crates`. The rule is that of
`cave_kernel::parity::crate_dirs`: nothing inside a crate is looked at, nor
`target`, hidden folders and links.

    from crate_dirs import crate_dirs, find_crate_dir
"""
from __future__ import annotations

from pathlib import Path


def _subfolders(folder: Path) -> list[Path]:
    if not folder.is_dir():
        return []
    return [
        p
        for p in sorted(folder.iterdir())
        if p.is_dir()
        and not p.is_symlink()
        and p.name != "target"
        and not p.name.startswith(".")
    ]


def _has_sources(folder: Path) -> bool:
    return (folder / "Cargo.toml").is_file() or (folder / "src").is_dir()


def _is_crate(folder: Path) -> bool:
    return _has_sources(folder) or (folder / "parity.manifest.toml").is_file()


def crate_dirs(root: Path) -> list[Path]:
    """The folders of all crates below `root`, sorted."""
    found = []
    for top in _subfolders(root / "crates"):
        if not _has_sources(top):
            found += [folder for folder in _subfolders(top) if _is_crate(folder)]
        if _is_crate(top):
            found.append(top)
    return sorted(found)


def find_crate_dir(root: Path, name: str) -> Path | None:
    """The folder of the crate with this name, or None."""
    return next((folder for folder in crate_dirs(root) if folder.name == name), None)
