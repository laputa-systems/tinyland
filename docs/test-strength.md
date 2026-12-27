# What the tests miss

`scripts/test-strength.py` shows two things: lines that no test runs, and changes to the code that no test notices. It
needs Python 3 and the pinned toolchain with its `llvm-tools` component (`rustup component add llvm-tools`), and no other
crate or program. It builds and changes only copies in `target/test-strength`, which take about 4 GB.

Run it where the workspace tests pass: with the settings of [AGENTS.md](../AGENTS.md), for a musl target, and on a machine
without `/dev/tty0` or in a mount namespace that hides it.

```sh
python3 scripts/test-strength.py self-test
python3 scripts/test-strength.py coverage
python3 scripts/test-strength.py coverage tinyland/src/server/lock.rs
python3 scripts/test-strength.py mutants --count 30 tinyland/src/server/lock.rs
python3 scripts/test-strength.py mutants tinyland/src/server/lock.rs:142
```

- **`self-test`** takes half a minute. It checks both commands on a small crate whose gaps are known: the one untested line, and the one
  comparison that nothing checks, must be found, and nothing else.
- **`coverage`** takes two to three minutes and lists the files with the most lines that no test ran, or those lines of the files named.
  A program that a test kills with SIGKILL leaves no record, so seatd's own lines are run more often than it says.
- **`mutants`** first runs the tests without a change, and stops if they fail. Then it makes one change at a time: it turns a
  comparison, an `&&` or a sign around, or removes a statement. It runs the unit tests of the crate, and then all tests of
  the crates that use it, until one fails. A change counts as noticed if a test fails, crashes, runs three times as long as
  before, or takes more than 6 GiB. Each change takes 15 to 45 seconds on four processors. The places are drawn with
  `--seed`, so a run can be repeated. Places on lines that the last `coverage` found unrun are only counted.

`MISSED` is a question and not a verdict: is a test missing, or does the change make no difference? Add a test for the
first, and try that line again.
