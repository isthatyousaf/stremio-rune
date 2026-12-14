"""Collect the Linux Cargo dependency notices for the local binary archive."""
import json
from pathlib import Path
import subprocess


def output(*command):
    return subprocess.check_output(command, text=True)


def licenses(package):
    directory = Path(package["manifest_path"]).parent
    paths = set()
    if package["license_file"]:
        paths.add(directory/package["license_file"])
    for root in (directory, directory/"licenses"):
        if root.is_dir():
            paths.update(file for file in root.iterdir()
                         if file.name.upper().startswith(("LICENSE", "COPYING", "NOTICE", "UNLICENSE")))
    for path in sorted(paths):
        if path.is_file() and path.stat().st_size < 256*1024:
            contents = path.read_text(encoding="utf-8", errors="replace")
            if "\x00" not in contents and contents.strip():
                yield contents.strip()


def main():
    host = next(line.split()[1] for line in output("rustc", "-vV").splitlines() if line.startswith("host:"))
    data = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", host))
    graph = {node["id"]: node["deps"] for node in data["resolve"]["nodes"]}
    stack = [data["resolve"]["root"]]
    enabled = set()
    while stack:
        key = stack.pop()
        if key in enabled:
            continue
        enabled.add(key)
        stack.extend(edge["pkg"] for edge in graph[key]
                     if any(dep["kind"] != "dev" for dep in edge["dep_kinds"]))
    print("Cargo packages for", host, "including build dependencies")
    notices = {}
    for package in sorted(data["packages"], key=lambda p: (p["name"], p["version"])):
        if package["id"] not in enabled or package["id"] in data["workspace_members"]:
            continue
        entry = package["name"] + " " + package["version"]
        refs = []
        for notice in licenses(package):
            refs.append(str(notices.setdefault(notice, len(notices) + 1)))
        print("\n" + entry, package["license"] or "See upstream project")
        if package["repository"]:
            print(package["repository"])
        if package["authors"]:
            print(", ".join(package["authors"]))
        if refs:
            print("See notice", ", ".join(refs))
    for text, number in notices.items():
        print("\n" + "=" * 72, "Notice", number, "\n", text, sep="\n")


if __name__ == "__main__":
    main()
