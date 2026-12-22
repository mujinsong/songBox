from setuptools import setup

setup(
    name="songbox",
    version="0.1.0",
    packages=["songbox"],
    package_data={"songbox": ["*.so", "*.pyd", "*.dylib", "py.typed", "*.pyi"]},
    include_package_data=True,
)
