#!/usr/bin/env python3
"""Show what the tests miss: code that no test runs, and changes to the code that no test notices.

  scripts/test-strength.py coverage [FILE...]             run every test and list the lines of each file that none ran
  scripts/test-strength.py mutants [options] FILE[:LINE]...  change FILEs in a copy, one place at a time, and run the tests
  scripts/test-strength.py self-test                      check both on a small crate with known gaps

It needs only the pinned toolchain with its llvm-tools component, and works in target/test-strength. The places to change
are drawn with --seed, so the same command on the same code gives the same list. docs/test-strength.md has the details."""
import argparse, json, os, random, re, resource, shutil, signal, subprocess, sys, tempfile, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

MEMORY = 6 << 30
TEST_FILE = re.compile(r"(^|/)(tests?|examples|harness|benches)(/|\.rs$)|_tests?\.rs$")
FAILED = re.compile(r"^test (\S+) .*FAILED$|^test (\S+) \.\.\. FAILED")


def cargo(root, *words, env=None, **options):
    return subprocess.run(["cargo", *words], cwd=root, env={**os.environ, **(env or {})}, text=True, **options)


def packages(root):
    """Each workspace package: its directory, and the packages whose tests also run its code."""
    found = json.loads(cargo(root, "metadata", "--locked", "--format-version=1", "--no-deps", check=True, stdout=subprocess.PIPE).stdout)["packages"]
    names = {package["name"] for package in found}
    needs = {package["name"]: {one["name"] for one in package["dependencies"]} & names for package in found}
    result = {}
    for package in found:
        users, more = set(), {package["name"]}
        while more:
            more = {name for name in names if needs[name] & more} - users - {package["name"]}
            users |= more
        result[package["name"]] = (Path(package["manifest_path"]).parent, sorted(users))
    return result


def executables(root, words, env):
    """Build tests and return (package directory, executable) for each, or None if the code does not compile."""
    built = cargo(root, "test", "--locked", "--no-run", "--message-format=json", *words, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if built.returncode:
        messages = [json.loads(line) for line in built.stdout.splitlines() if line.startswith("{")]
        return None, "".join(one["message"].get("rendered") or "" for one in messages if one.get("reason") == "compiler-message") + built.stderr
    found = [json.loads(line) for line in built.stdout.splitlines() if line.startswith("{")]
    return [(Path(one["manifest_path"]).parent, one["executable"]) for one in found if one.get("executable") and one["profile"]["test"]], ""


def end(child):
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def run_until_failure(directory, executable, env, limit, running=None):
    """Run one test executable. Return what failed first, or None if every test passed."""
    running = set() if running is None else running
    child = subprocess.Popen([executable], cwd=directory, env={**os.environ, **env}, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, text=True, errors="replace", start_new_session=True)
    running.add(child)
    # A change can make a loop endless that takes memory.
    resource.prlimit(child.pid, resource.RLIMIT_AS, (MEMORY, MEMORY))
    late = []
    timer = threading.Timer(limit, lambda: (late.append(True), end(child)))
    timer.start()
    failed = None
    try:
        for line in child.stdout:
            match = FAILED.search(line.rstrip())
            if match:
                failed = match.group(1) or match.group(2)
                break
    finally:
        timer.cancel()
        if failed or late:
            end(child)
        child.stdout.close()
        code = child.wait()
        running.discard(child)
    if late:
        return f"no end after {limit:.0f} s"
    return failed or (f"exit {code}" if code else None)


# Coverage.

def llvm(root, name):
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=root, text=True, stdout=subprocess.PIPE, check=True).stdout.strip()
    for path in Path(sysroot).glob(f"lib/rustlib/*/bin/{name}"):
        return str(path)
    sys.exit(f"{name} is not in the pinned toolchain: rustup component add llvm-tools")


def read_lcov(text):
    counts, current = {}, None
    for line in text.splitlines():
        if line.startswith("SF:"):
            current = counts.setdefault(line[3:], {})
        elif line.startswith("DA:"):
            number, count = line[3:].split(",")[:2]
            current[int(number)] = max(current.get(int(number), 0), int(count))
    return counts


def coverage(root, work, files):
    tree, profiles = work / "tree", work / "profiles"
    copy_tree(root, tree)
    shutil.rmtree(profiles, ignore_errors=True)
    profiles.mkdir(parents=True)
    env = {"RUSTFLAGS": f"{os.environ.get('RUSTFLAGS', '')} -C instrument-coverage".strip(), "CARGO_TARGET_DIR": str(work / "coverage-target"),
           "LLVM_PROFILE_FILE": str(profiles / "%p-%m.profraw"), "RUSTC_WRAPPER": ""}
    tests, error = executables(tree, ["--workspace"], env)
    if tests is None:
        sys.exit(error)
    bad = [f"{Path(executable).name}: {failed}" for directory, executable in tests
           if (failed := run_until_failure(directory, executable, env, 900))]
    if bad:
        sys.exit("the tests do not pass here:\n  " + "\n  ".join(bad))
    merged = work / "all.profdata"
    raw = [str(path) for path in profiles.iterdir()]
    subprocess.run([llvm(root, "llvm-profdata"), "merge", "-sparse", *raw, "-o", str(merged)], check=True)
    shutil.rmtree(profiles)
    # The programs that the tests start have code of their own.
    programs = [str(path) for path in (work / "coverage-target").glob("**/debug/*") if path.is_file() and os.access(path, os.X_OK) and not path.suffix]
    objects = [word for executable in [executable for _, executable in tests] + programs for word in ("-object", executable)]
    lcov = subprocess.run([llvm(root, "llvm-cov"), "export", "-format=lcov", f"--instr-profile={merged}", *objects],
                          text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True).stdout
    counts = {str(Path(path).relative_to(tree)): lines for path, lines in read_lcov(lcov).items() if Path(path).is_relative_to(tree)}
    counts = {path: lines for path, lines in counts.items() if not TEST_FILE.search(path)}
    for path, lines in counts.items():
        for number in test_lines((tree / path).read_text().splitlines()):
            lines.pop(number, None)
    (work / "coverage.json").write_text(json.dumps(counts))
    for path in files:
        if path not in counts:
            sys.exit(f"{path}: no compiled code of the workspace")
    total = missed = 0
    for path, lines in sorted(counts.items(), key=lambda one: -sum(count == 0 for count in one[1].values())):
        unrun = sorted(number for number, count in lines.items() if count == 0)
        total, missed = total + len(lines), missed + len(unrun)
        if not files:
            print(f"{path}: {len(unrun)} of {len(lines)} lines not run")
        elif path in files:
            source = (tree / path).read_text().splitlines()
            for number in unrun:
                if source[number - 1].strip(" })];,{"):
                    print(f"{path}:{number}: {source[number - 1].strip()}")
    if not files:
        print(f"all: {missed} of {total} lines not run")


# Mutants.

SWAPS = [(" == ", " != "), (" != ", " == "), (" <= ", " < "), (" >= ", " > "), (" < ", " <= "), (" > ", " >= "), (" && ", " || "), (" || ", " && "),
         (" + ", " - "), (" - ", " + "), ("true", "false"), ("false", "true"), ("if !", "if "), (".min(", ".max("), (".max(", ".min("),
         (".is_some()", ".is_none()"), (".is_none()", ".is_some()"), (".any(", ".all("), (".all(", ".any(")]
STATEMENT = re.compile(r"^\s*(?:(?!return\b|let\b|break\b|continue\b|use\b)[\w.*]+(?:::\w+)*(?:\.\w+)*\(.*\)|\*?[\w.]+(?:\[[^\]]*\])? [-+|&]?= .+)\??;$")
QUIET = re.compile(r"^\s*(//|#\[|#!\[|use |pub use |const .*: &str)|\b(eprintln|println|assert|assert_eq|assert_ne|debug_assert|debug_assert_eq)!\(")


def test_lines(source):
    """The numbers of the lines that belong to items marked #[cfg(test)]."""
    inside, end = set(), None
    for number, line in enumerate(source, 1):
        if end is None and line.strip().startswith("#[cfg(test)]"):
            end = line[: len(line) - len(line.lstrip())]
            inside.add(number)
        elif end is not None:
            inside.add(number)
            if line in (end + "}", end + "};") or (line.startswith(end) and not line.startswith(end + " ") and line.rstrip().endswith((";", "}"))):
                end = None
    return inside


def places(path, text, counts):
    """Every change that can be made to a file: (line, what, new line). Lines that no test runs are left out."""
    source, found, unrun = text.splitlines(), [], 0
    skip = test_lines(source)
    for number, line in enumerate(source, 1):
        if number in skip or QUIET.search(line):
            continue
        code = re.sub(r'"(?:[^"\\]|\\.)*"', lambda one: "\0" * len(one.group()), line).split("//")[0]
        here = []
        for old, new in SWAPS:
            for match in re.finditer(re.escape(old), code):
                at = match.start()
                if old in ("true", "false") and re.search(r"\w", code[at - 1 : at] + code[match.end() : match.end() + 1]):
                    continue
                if old in (" < ", " > ") and re.match(r"\s*(impl|pub fn|fn|where)\b", code):
                    continue
                here.append((number, f"{old.strip()} to {new.strip()}", line[:at] + new + line[match.end() :]))
        if STATEMENT.match(code.rstrip()) and code.count("(") == code.count(")") and code.count("{") == code.count("}"):
            here.append((number, "removed", line[: len(line) - len(line.lstrip())]))
        if here and counts is not None and counts.get(number, 1) == 0:
            unrun += len(here)
        else:
            found += here
    return found, unrun


def copy_tree(root, tree):
    """Copy the files that git knows and new ones. Only what differs gets a new time, so that cargo builds that again."""
    listed = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=root, stdout=subprocess.PIPE, check=True).stdout
    wanted = {name for name in os.fsdecode(listed).split("\0") if name and (root / name).is_file()}
    if tree.exists():
        for path in [path for path in tree.rglob("*") if path.is_file() and str(path.relative_to(tree)) not in wanted]:
            path.unlink()
    for name in wanted:
        target = tree / name
        if not target.exists() or target.read_bytes() != (root / name).read_bytes():
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(root / name, target)


def mutants(root, work, wanted, count, seed):
    """Try changes in the wanted files, or on one of their lines where a line is given."""
    files = sorted({name for name, _ in wanted})
    tree = work / "tree"
    copy_tree(root, tree)
    known_lines = work / "coverage.json"
    counts = {}
    if known_lines.exists() and all(known_lines.stat().st_mtime > (root / name).stat().st_mtime for name in files):
        counts = {path: {int(number): count for number, count in lines.items()} for path, lines in json.loads(known_lines.read_text()).items()}
    else:
        print("no coverage newer than these files: lines that no test runs are tried too", flush=True)
    known, order, unrun = packages(tree), [], 0
    for name in files:
        owner = max((package for package, (directory, _) in known.items() if (tree / name).is_relative_to(directory)), key=lambda one: len(str(known[one][0])))
        found, left_out = places(name, (tree / name).read_text(), counts.get(name))
        lines = {line for one, line in wanted if one == name}
        found = [one for one in found if None in lines or one[0] in lines]
        unrun += left_out
        order += [(name, owner, *one) for one in found]
    print(f"{len(order)} places to change, {unrun} more on lines that no test runs", flush=True)
    random.Random(seed).shuffle(order)
    env = {"CARGO_TARGET_DIR": str(work / "target"), "CARGO_PROFILE_TEST_DEBUG": "0", "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_BUILD_WARNINGS": "allow"}
    limits = {}

    def stages(owner):
        return [["-p", owner, "--lib"], [word for package in [owner, *known[owner][1]] for word in ("-p", package)]]

    def first_failure(owner, learn):
        """Run the owner's own tests, then all tests that use it. Return what failed, "does not build", or None."""
        done = set()
        for words in stages(owner):
            tests, error = executables(tree, words, env)
            if tests is None:
                if "no library targets found" in error:
                    continue
                return "does not build"
            new = {}
            for directory, executable in tests:
                key = Path(executable).name.rsplit("-", 1)[0] + str(directory)
                if key not in done:
                    new[key] = (directory, executable)
            done |= new.keys()
            started = time.monotonic()

            def one(key):
                failed = None if first else run_until_failure(*new[key], env, limits.get(key, 900), running)
                if learn:
                    limits[key] = 20 + 3 * (time.monotonic() - started)
                if failed and not first:
                    first.append(failed)
                    for child in list(running):
                        end(child)

            first, running = [], set()
            with ThreadPoolExecutor(4) as pool:
                list(pool.map(one, new))
            if first:
                return first[0]
        return None

    # Tests also start programs of packages that theirs does not name.
    if cargo(tree, "build", "--locked", "--workspace", "--quiet", env=env).returncode:
        sys.exit("the workspace does not build")
    for owner in sorted({one[1] for one in order}):
        if failed := first_failure(owner, True):
            sys.exit(f"the tests of {owner} do not pass here without a change: {failed}")
    caught, missed, unbuilt = 0, [], 0
    for name, owner, number, what, line in order:
        if caught + len(missed) == count:
            break
        path = tree / name
        before = path.read_text()
        lines = before.splitlines()
        lines[number - 1] = line
        path.write_text("\n".join(lines) + "\n")
        try:
            failed = first_failure(owner, False)
        finally:
            path.write_text(before)
        if failed == "does not build":
            unbuilt += 1
            continue
        place = f"{name}:{number}: {what}: {before.splitlines()[number - 1].strip()}"
        if failed:
            caught += 1
            print(f"noticed {place}  [{failed}]", flush=True)
        else:
            missed.append(place)
            print(f"MISSED  {place}", flush=True)
    print(f"{caught} noticed, {len(missed)} missed, {unbuilt} left out because they do not build")
    for place in missed:
        print(f"MISSED  {place}")
    return caught, missed


# The self-test.

SELF_TEST = '''pub fn checked(a: u32, b: u32) -> bool {
    a < b
}
pub fn ignored(a: u32, b: u32) -> bool {
    a == b
}
pub fn endless(mut a: u32) -> u32 {
    while a > 0 {
        a = a - 1;
    }
    a
}
pub fn never(a: u32) -> u32 {
    a + 1
}
#[cfg(test)]
mod tests {
    #[test]
    fn works() {
        assert!(super::checked(1, 2) && !super::checked(2, 2));
        let _ = super::ignored(1, 2);
        assert_eq!(super::endless(3), 0);
    }
}
'''


def self_test():
    with tempfile.TemporaryDirectory() as name:
        root = Path(name).resolve()
        (root / "src").mkdir()
        (root / "Cargo.toml").write_text('[package]\nname = "strength-self-test"\nversion = "0.0.0"\nedition = "2021"\n')
        (root / "Cargo.lock").write_text('version = 4\n\n[[package]]\nname = "strength-self-test"\nversion = "0.0.0"\n')
        shutil.copy(Path(__file__).resolve().parent.parent / "rust-toolchain.toml", root)
        (root / ".gitignore").write_text("target\n")
        (root / "src/lib.rs").write_text(SELF_TEST)
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)
        work = root / "target/test-strength"
        coverage(root, work, [])
        unrun = [int(number) for number, count in json.loads((work / "coverage.json").read_text())["src/lib.rs"].items() if count == 0]
        assert unrun and all(13 <= number <= 15 for number in unrun), f"lines not run: {unrun}"
        caught, missed = mutants(root, work, [("src/lib.rs", None)], 1000, 1)
        # The untested comparison is missed. The tested ones, and the loop that no longer ends, are noticed.
        assert [place.split(": ")[0] for place in missed] == ["src/lib.rs:5"], missed
        assert caught >= 3, caught
        assert (root / "src/lib.rs").read_text() == SELF_TEST
    print("self-test: ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("coverage").add_argument("files", nargs="*")
    changes = commands.add_parser("mutants")
    changes.add_argument("--count", type=int, default=60, help="how many changes to try (default 60)")
    changes.add_argument("--seed", type=int, default=1)
    changes.add_argument("files", nargs="+")
    commands.add_parser("self-test")
    options = parser.parse_args()
    if options.command == "self-test":
        return self_test()
    root = Path(__file__).resolve().parent.parent
    work = root / "target/test-strength"
    wanted = []
    for word in options.files:
        name, _, line = word.partition(":")
        wanted.append((str(Path(name).resolve().relative_to(root)), int(line) if line else None))
    for name, _ in wanted:
        if TEST_FILE.search(name) or not (root / name).is_file():
            sys.exit(f"{name}: not a source file of the workspace")
    if options.command == "coverage":
        coverage(root, work, [name for name, _ in wanted])
    else:
        mutants(root, work, wanted, options.count, options.seed)


if __name__ == "__main__":
    main()
