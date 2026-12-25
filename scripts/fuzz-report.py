#!/usr/bin/env python3
"""Describe what `make fuzz` found: a Markdown file for each input in artifacts/.

    scripts/fuzz-report.py OUT_DIR

The first line of a file is a title that stays the same when the fuzzer finds the same problem
again with another input. Each input is made as small as it gets in ten seconds. For CI, but it
works after a local run too.
"""

import base64
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
FUZZ = ROOT / "crates/datalog/fuzz"
SECONDS = 10
# An issue can't have more than 65,536 characters.
MOST = 8_000


def run(target, *args):
    version = subprocess.run(["rustc", "-vV"], cwd=ROOT, capture_output=True, text=True, check=True)
    host = re.search(r"^host: (.*)$", version.stdout, re.M)[1]
    binary = ROOT / "target/fuzz" / host / "release" / target
    done = subprocess.run([binary, "-timeout=5", *args], cwd=FUZZ, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=SECONDS + 60,
                          env={**os.environ, "RUST_BACKTRACE": "1"})
    return done.returncode, done.stdout.decode(errors="replace")


def smallest(target, kind, found, small):
    """A shorter input that fails too, or the same one."""
    if kind == "crash":
        run(target, "-minimize_crash=1", f"-max_total_time={SECONDS}",
            f"-exact_artifact_path={small}", found)
        if small.exists() and run(target, small)[0] != 0:
            return small
    return found


def block(text):
    """As code, whatever is in it: so it can't end the block or mention anybody."""
    return "~~~~~~text\n" + text.replace("~~~", "~ ~ ~")[:MOST].rstrip() + "\n~~~~~~\n"


def describe(path, scratch):
    target, kind, name = path.name.split("-", 2)
    small = smallest(target, kind, path, scratch / path.name)
    data = small.read_bytes()
    failed, log = run(target, small)
    # Our own functions, innermost first. No line numbers in the title: they change all the time.
    frames = re.findall(r"^ *\d+: (.*)\n +at \S*crates/datalog/(\S+):(\d+):\d+$", log, re.M)
    where = "`{}` ({})".format(*frames[0][:2]) if frames else "an unknown place"
    said = re.search(r"^thread .* panicked at .*?(?=^stack backtrace|^note:|^==)", log, re.M | re.S)
    code = base64.b64encode(data).decode()
    if len(code) > MOST:
        code = "'(too long: take it from the artifact of this run)'"
    text = f"""Fuzzing `{target}`: {kind} in {where}

The fuzz target `{target}` found an input of {len(data)} bytes that fails.

{block(said[0] if said else log[-1500:])}
The input, as Python would write it:

{block(repr(data))}
To repeat it, from `crates/datalog/fuzz`:

~~~~~~sh
mkdir -p regressions/{target}
base64 -d > regressions/{target}/{name[:12]} <<< {code}
make -C ../../.. fuzz-replay
~~~~~~

Fix it and commit that file too, so that it is tried again from then on{"" if target != "blocks" else
" when fuzzing. For `cargo test`, write a test in `src/search/fuzz.rs`"}.
"""
    if not failed:
        text += "\nIt didn't fail when it ran again by itself, so it may depend on time or memory.\n"
    if frames:
        calls = "\n".join(f"{name}  {file}:{line}" for name, file, line in frames)
        text += f"\n<details><summary>Calls</summary>\n\n{block(calls)}\n</details>\n"
    return text


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    found = sorted((FUZZ / "artifacts").glob("*-*-*"))
    with tempfile.TemporaryDirectory() as scratch, ThreadPoolExecutor(4) as pool:
        texts = pool.map(lambda path: describe(path, Path(scratch)), found)
        for path, text in zip(found, texts):
            (out / f"{path.name}.md").write_text(text)
            print(text.split("\n", 1)[0])


if __name__ == "__main__":
    main()
