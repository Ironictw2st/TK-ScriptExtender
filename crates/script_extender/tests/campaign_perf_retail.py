"""Compare the Rust campaign patches with the stock 1.7.2.0 code offline.

Run the supplied TW3K_Perf_Source kit's check.py all first, including both maps.
Then run python tests/campaign_perf_retail.py PATH/TO/tkperf/_lab [--bench]
from the script_extender crate with 64-bit Windows Rust and Cargo on PATH.

Only use a trusted, locally built _lab. Its native test programs exercise a copy
of the game code. All builds and test outputs here go into a temporary directory.
The two fixture exports exist only in that copy of the extender.
"""
import argparse
import csv
import filecmp
import hashlib
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile


WORKSPACE = Path(__file__).resolve().parents[3]
IMAGE_SHA256 = "9e405eb7bcd58c607d6dd44351abb913747913b19eb857ea27ea40a7409a88cf"
DLL = "tkperf_example.dll"  # fixture.h verifies this exact name after FreeLibrary.

# fixture.h passes a two-int stand-in for the Lua stack. Test the real patch
# transaction and status values without loading scripts or starting SE bootstrap.
ADAPTER = r"""
mod retail_fixture {
    use super::SESSION;
    use std::sync::Once;

    #[repr(C)]
    pub struct Args { on: i32, status: i32 }

    #[no_mangle]
    pub unsafe extern "C" fn tkperf_session(args: *mut Args) -> i32 {
        let Some(args) = args.as_mut() else { return 0 };
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let (base, size) = crate::process::main_module();
            crate::status::record_image(base, 0x69ce4c84, size, "Steam");
            super::install(base);
            let mut session = SESSION.get().unwrap().lock().unwrap();
            assert!(session.rules_ready && session.patches.is_some());
            // The kit prints "48 resets" but its loop is empty. Exercise actual
            // reloads and ensure inventory entries never accumulate across them.
            if std::env::var_os("SE_TEST_RELOADS").is_some() {
                for _ in 0..48 {
                    assert!(session.switch(true));
                    assert_eq!(session.current, [1, 1, 1]);
                    assert_eq!(crate::status::patch_count(), 4 + 75);
                    assert!(session.switch(false));
                    assert_eq!(session.current, [0, 0, 0]);
                    assert_eq!(crate::status::patch_count(), 4);
                }
            }
        });
        let mut session = SESSION.get().unwrap().lock().unwrap();
        session.switch(args.on != 0);
        args.status = session.current[0];
        1
    }

    #[no_mangle]
    pub unsafe extern "C" fn tkperf_tasks_status(args: *mut Args) -> i32 {
        let Some(args) = args.as_mut() else { return 0 };
        args.status = SESSION.get().unwrap().lock().unwrap().current[1];
        1
    }
}
"""


def build_fixture(work, suite):
    for filename in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(WORKSPACE / filename, work / filename)
    shutil.copytree(WORKSPACE / "crates", work / "crates",
                    ignore=shutil.ignore_patterns("target", "__pycache__"))
    src = work / "crates/script_extender/src"
    lib = src / "lib.rs"
    text = lib.read_text(encoding="utf-8")
    start = text.index("pub extern \"system\" fn DllMain(")
    end = text.index("fn bootstrap()", start)
    if "std::thread::spawn" not in text[start:end] or "mod campaign_perf;" not in text:
        raise SystemExit("The extender entry point changed. Check the offline adapter.")
    # Keep the DLL handle available to the code under test. Never start the game hooks.
    lib.write_text(text[:start] + """
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        SELF_HMODULE.store(hinst as usize, Ordering::Relaxed);
        unsafe { DisableThreadLibraryCalls(hinst) };
    }
    1
}

#[allow(dead_code)]
""" + text[end:], encoding="utf-8")
    with (src / "campaign_perf/mod.rs").open("a", encoding="utf-8") as module:
        module.write(ADAPTER)
    target = "x86_64-pc-windows-msvc"
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "script_extender",
                    "--target", target, "--target-dir", "target"], cwd=work, check=True)
    shutil.copyfile(work / "target" / target / "release/script_extender.dll", suite / DLL)
    (suite / "script_extender.cfg").write_text("campaign_ai_perf=1\ncampaign_event_rules=1\n", encoding="ascii")


def run(suite, name, *args):
    cmd = [suite / (name + ".exe"), "image.bin", ".\\" + DLL, *args]
    env = os.environ.copy()
    if name == "tasktest":
        env["SE_TEST_RELOADS"] = "1"
    result = subprocess.run(cmd, cwd=suite, env=env, stdout=subprocess.PIPE, text=True, check=True)
    return result.stdout


def compare(tests, suite, filename):
    expected = tests / ("old." + filename)
    actual = suite / ("new." + filename)
    if not actual.stat().st_size or not filecmp.cmp(expected, actual, shallow=False):
        raise SystemExit(f"{actual.name} differs from the stock output {expected}")
    print(f"PASS {actual.name} matches {expected.name} ({actual.stat().st_size:,} bytes)")


def verify(tests, suite):
    print(run(suite, "tasktest", "new", "new.bin"), end="")
    compare(tests, suite, "bin")
    print(run(suite, "frames", "new.frames", "1"), end="")
    compare(tests, suite, "frames")
    for case in ("score", "select", "zone", "bounds", "route"):
        output = run(suite, "verify", case)
        if "PASS" not in output:
            raise SystemExit(f"Missing verification result for {case}:\n{output}")
        if case != "route":
            print(output, end="")
            continue
        rows = [row for row in csv.reader(output.splitlines()) if row and row[0] == "check"]
        total = sum(int(row[3]) for row in rows)
        if total != 616 or {row[1] for row in rows} != {"main", "dlc07"}:
            raise SystemExit(f"Incomplete route coverage ({total} queries)")
        print(f"PASS {total} routes on two maps ({sum(int(row[4]) for row in rows):,} queue pops)")


def benchmark(suite):
    print("Offline component timings, median paired reduction in elapsed time")
    for case, count in (("tbench", 72), ("zbench", 24), ("timing", 256)):
        output = run(suite, "verify", case)
        rows = list(csv.DictReader(output.splitlines()))
        if len(rows) != count:
            raise SystemExit(f"Incomplete timing results for {case}")
        samples = {}
        for row in rows:
            saved = 1 - float(row["optimized"]) / float(row["original"])
            samples.setdefault(row["case"], []).append(saved)
        for name, values in samples.items():
            print(f"{name:12} {statistics.median(values):+7.2%} ({len(values)} pairs)")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lab", type=Path, help="tkperf/_lab after check.py all")
    parser.add_argument("--bench", action="store_true", help="also time scoring, control and routes")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("Requires Windows x64")
    tests = args.lab.resolve() / "tests"
    with tempfile.TemporaryDirectory(prefix="se-campaign-") as tmp:
        work = Path(tmp)
        suite = work / "fixture"
        suite.mkdir()
        # The .exe directory is also a DLL search location. Copy only the
        # fixture programs and inputs, leaving the kit's reference DLL behind.
        for filename in ("image.bin", "main.cases", "main.test", "dlc07.cases", "dlc07.test",
                         "tasktest.exe", "frames.exe", "verify.exe"):
            shutil.copyfile(tests / filename, suite / filename)
        if hashlib.sha256((suite / "image.bin").read_bytes()).hexdigest() != IMAGE_SHA256:
            raise SystemExit("Unexpected game image. Use the verified 1.7.2.0 fixture.")
        build_fixture(work, suite)
        verify(tests, suite)
        if args.bench:
            benchmark(suite)


if __name__ == "__main__":
    main()
