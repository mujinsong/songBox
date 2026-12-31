from __future__ import annotations

import shutil
from pathlib import Path

from setuptools import Distribution, setup
from setuptools.command.bdist_wheel import bdist_wheel as _bdist_wheel
from setuptools.command.build_py import build_py as _build_py

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
PKG_ASSETS = HERE / "songbox" / "assets"


def _sync_repo_assets() -> None:
    """Refresh bundled built-in assets when building inside the SongBox source tree."""
    built_wasm = (
        REPO_ROOT
        / "moonbit"
        / "guest-sdk"
        / "target"
        / "wasm"
        / "release"
        / "build"
        / "finrisk_env"
        / "finrisk_env.wasm"
    )
    artifact_wasm = REPO_ROOT / "artifacts" / "finrisk_env.wasm"
    if built_wasm.is_file() and artifact_wasm.is_file():
        src_wasm = (
            built_wasm
            if built_wasm.stat().st_mtime > artifact_wasm.stat().st_mtime
            else artifact_wasm
        )
    elif built_wasm.is_file():
        src_wasm = built_wasm
    else:
        src_wasm = artifact_wasm
    src_skill = REPO_ROOT / "moonbit" / "guest-sdk" / "src" / "finrisk_env" / "SKILL.md"
    src_ecom = REPO_ROOT / "examples" / "ecommerce_refund_env.yaml"

    copies = [
        (src_wasm, PKG_ASSETS / "finrisk" / "finrisk_env.wasm"),
        (src_skill, PKG_ASSETS / "finrisk" / "SKILL.md"),
        (src_ecom, PKG_ASSETS / "ecommerce" / "ecommerce_refund_env.yaml"),
    ]
    for src, dst in copies:
        if src.is_file():
            if dst.is_file() and dst.stat().st_size > 0 and dst.stat().st_mtime > src.stat().st_mtime:
                continue
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)

    native_candidates = [
        (REPO_ROOT / "target" / "release" / "lib_native.so", HERE / "songbox" / "_native.abi3.so"),
        (REPO_ROOT / "target" / "release" / "lib_native.dylib", HERE / "songbox" / "_native.abi3.so"),
        (REPO_ROOT / "target" / "release" / "native.dll", HERE / "songbox" / "_native.pyd"),
    ]
    for src, dst in native_candidates:
        if src.is_file():
            if dst.is_file() and dst.stat().st_size > 0 and dst.stat().st_mtime >= src.stat().st_mtime:
                break
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
            break


class BinaryDistribution(Distribution):
    """Force setuptools to emit a platform-specific wheel for the prebuilt abi3 extension."""

    def has_ext_modules(self) -> bool:
        return True


class BuildPyWithAssets(_build_py):
    def run(self) -> None:
        _sync_repo_assets()
        super().run()


class Abi3BdistWheel(_bdist_wheel):
    def finalize_options(self) -> None:
        self.py_limited_api = "cp39"
        super().finalize_options()
        self.root_is_pure = False

    def get_tag(self) -> tuple[str, str, str]:
        _impl, _abi, plat = super().get_tag()
        return ("cp39", "abi3", plat)


setup(
    distclass=BinaryDistribution,
    cmdclass={
        "build_py": BuildPyWithAssets,
        "bdist_wheel": Abi3BdistWheel,
    },
)
