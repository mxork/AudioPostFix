"""Prints the licenses of every crate in the wizard and the CLI. usage: licenses.py TARGET"""
import json, pathlib, subprocess, sys

meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", sys.argv[1]]))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
todo = [i for i, p in packages.items() if p["name"] in ("voiceclean", "voiceclean-wizard")]
seen = set()
while todo:
    i = todo.pop()
    if i not in seen:
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
print("Libraries inside the programs. The source of each is at its address and on https://crates.io.\n")
for p in sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: p["name"]):
    print("=" * 78, f'{p["name"]} {p["version"]}, {p["license"]}, {p["repository"] or "crates.io"}', sep="\n")
    root = pathlib.Path(p["manifest_path"]).parent
    for f in sorted(root.rglob("*")):
        if f.is_file() and f.name.lower().startswith(("license", "licence", "copying", "copyright", "notice", "ofl", "ufl")) and f.suffix.lower() in ("", ".txt", ".md"):
            print(f"\n--- {f.relative_to(root)}\n", f.read_text(errors="replace"), sep="\n")
