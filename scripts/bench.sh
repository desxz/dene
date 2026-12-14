#!/usr/bin/env bash
# Reproducible performance harness. Generates a synthetic tree with
# unique file contents (so content-addressed capture cannot dedupe),
# then times the hot paths that matter: run, first/warm checkpoint,
# hammer throughput, and the persistent store footprint.
#
#   scripts/bench.sh                 # print table + CSV
#   scripts/bench.sh --check         # fail if a default-size ceiling regresses
#   scripts/bench.sh --files 100000  # custom tree size
#
# Requires: python3, the dene binary at target/release/dene (or $DENE).
set -euo pipefail

exec python3 - "$@" <<'PY'
import argparse, hashlib, json, os, shutil, statistics, subprocess, sys, tempfile, time

ROOT = os.getcwd()
DENE = os.environ.get("DENE") or os.path.join(ROOT, "target", "release", "dene")

# Ceilings are for the default 10k-file tree on the development machine
# (Apple silicon, APFS). They guard against regressions, not absolute speed.
CEILINGS = {
    "run_apply_s": 0.60,
    "run_no_change_s": 0.50,
    "checkpoint_first_s": 1.20,
    "checkpoint_warm_s": 0.15,
    "hammer_per_run_s": 0.20,
    # Audit scenarios (2026-12-14): ceilings start at the measured
    # baseline and tighten as the fix tasks land.
    "run_wide_s": 0.60,
    "run_touch_all_s": 3.60,
    "checkpoint_large_edit_s": 0.40,
    "turn_steady_s": 0.11,
    "store_manifest_mb": 0.80,
    "store_blob_mb": 1.20,
    "store_logical_mb": 3.00,
    "checkpoint_first_disk_mb": 2.50,
}


def make_tree(base, files):
    """Unique 195-byte contents: hash(d-f) repeated, in 100 dirs."""
    per_dir = max(1, files // 100)
    made = 0
    for d in range(100):
        sub = os.path.join(base, f"pkg{d:03d}")
        os.makedirs(sub, exist_ok=True)
        for f in range(per_dir):
            if made >= files:
                return
            content = hashlib.sha256(f"{d}-{f}".encode()).hexdigest() * 3 + "\n"
            with open(os.path.join(sub, f"f{f:03d}.txt"), "w") as fh:
                fh.write(content)
            made += 1


def timed(cmd, cwd, env, reps=3, wait_tmp=None):
    times = []
    for _ in range(reps):
        if wait_tmp:
            wait_trash_empty(wait_tmp)
        start = time.perf_counter()
        res = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
        times.append(time.perf_counter() - start)
        if res.returncode != 0:
            sys.exit(f"command failed ({res.returncode}): {' '.join(cmd)}\n{res.stderr}")
    if wait_tmp:
        wait_trash_empty(wait_tmp)
    return statistics.median(times), times


def store_mb(path):
    """(manifests, blobs) logical MB under the checkpoint store."""
    manifests = blobs = 0
    for dirpath, _, names in os.walk(path):
        for name in names:
            try:
                size = os.path.getsize(os.path.join(dirpath, name))
            except OSError:
                continue
            if name.endswith(".json"):
                manifests += size
            elif "blobs" in dirpath:
                blobs += size
    return round(manifests / 1048576, 2), round(blobs / 1048576, 2)


def disk_used_bytes(path):
    st = os.statvfs(path)
    return (st.f_blocks - st.f_bavail) * st.f_frsize


def sync_disks():
    if hasattr(os, "sync"):
        os.sync()


def wait_trash_empty(tmp):
    trash = os.path.join(tmp, "dene_trash")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        try:
            if not os.listdir(trash):
                return
        except FileNotFoundError:
            return
        time.sleep(0.02)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--files", type=int, default=10000)
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    if args.check and args.files != 10000:
        sys.exit("--check is calibrated for --files 10000")

    if not os.path.exists(DENE):
        sys.exit(f"dene binary not found: {DENE} (cargo build --release --locked)")

    base = tempfile.mkdtemp(prefix="dene-bench-")
    ws = os.path.join(base, "ws")
    tmp = os.path.join(base, "tmp")
    os.makedirs(ws); os.makedirs(tmp)
    make_tree(ws, args.files)
    # Strip ambient DENE_* hook knobs (quiet mode disables retention and
    # summaries) so the benchmark measures the normal CLI.
    env = {k: v for k, v in os.environ.items()
           if not k.startswith("DENE_") and k != "SNAP_NO_OVERLAY"}
    env["TMPDIR"] = tmp
    results = {}

    try:
        results["run_apply_s"], _ = timed(
            [DENE, "run", "--apply", "--", "sh", "-c", "echo x >> pkg000/f000.txt"], ws, env,
            wait_tmp=tmp)
        results["run_no_change_s"], _ = timed(
            [DENE, "run", "--no-retain", "--", "true"], ws, env, wait_tmp=tmp)
        # Let async teardown of the run sandboxes finish before timing
        # the store, so background rm does not contend with capture.
        wait_trash_empty(tmp)
        # Fresh store per repetition: the first capture hashes everything.
        first = []
        first_disk = []
        for i in range(3):
            shutil.rmtree(os.path.join(tmp, "dene_workspaces"), ignore_errors=True)
            sync_disks()
            before = disk_used_bytes(tmp)
            start = time.perf_counter()
            subprocess.run([DENE, "checkpoint", "create", f"first{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
            first.append(time.perf_counter() - start)
            sync_disks()
            first_disk.append(max(0, disk_used_bytes(tmp) - before))
        results["checkpoint_first_s"] = statistics.median(first)
        # min over trials filters unrelated system writes to the shared volume.
        results["checkpoint_first_disk_mb"] = round(min(first_disk) / 1048576, 2)
        warm = []
        for i in range(3):
            with open(os.path.join(ws, "pkg001", "f001.txt"), "a") as fh:
                fh.write(f"warm{i}\n")
            start = time.perf_counter()
            subprocess.run([DENE, "checkpoint", "create", f"warm{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
            warm.append(time.perf_counter() - start)
        results["checkpoint_warm_s"] = statistics.median(warm)
        # Twenty checkpoints for the store footprint.
        for i in range(20):
            with open(os.path.join(ws, "pkg002", "f002.txt"), "a") as fh:
                fh.write(f"store{i}\n")
            subprocess.run([DENE, "checkpoint", "create", f"store{i}"], cwd=ws, env=env,
                           check=True, capture_output=True)
        store = os.path.join(tmp, "dene_workspaces", "checkpoints")
        results["store_manifest_mb"], results["store_blob_mb"] = store_mb(store)
        results["store_logical_mb"] = round(int(subprocess.run(
            ["du", "-sk", store], capture_output=True, text=True).stdout.split()[0]) / 1024, 2)
        results["store_files"] = sum(
            len(names) for _, _, names in os.walk(store))

        n = 8
        start = time.perf_counter()
        subprocess.run([DENE, "hammer", "-n", str(n), "-j", "4", "--", "true"],
                       cwd=ws, env=env, check=True, capture_output=True)
        results["hammer_per_run_s"] = (time.perf_counter() - start) / n
        wait_trash_empty(tmp)

        # Wide tree: every file sits in the workspace root, so no
        # subdirectory can be kernel-cloned as one subtree.
        ws_wide = os.path.join(base, "ws_wide")
        os.makedirs(ws_wide)
        for i in range(args.files):
            with open(os.path.join(ws_wide, f"f{i:05d}.txt"), "w") as fh:
                fh.write("x" * 200)
        results["run_wide_s"], _ = timed(
            [DENE, "run", "--no-retain", "--", "true"], ws_wide, env, wait_tmp=tmp)

        # Touch-all apply: the mutator appends one byte to every file,
        # so diff, retention (off), line stats, and apply all see the
        # full tree changed. The mutator runs in-process (no per-file
        # process spawns polluting the measurement).
        mutator = ("import os\nfor dp,_,ns in os.walk('.'):\n"
                   " for n in ns:\n  open(os.path.join(dp,n),'a').write('a')\n")
        results["run_touch_all_s"], _ = timed(
            [DENE, "run", "--apply", "--no-retain", "--", "python3", "-c", mutator],
            ws, env, reps=2, wait_tmp=tmp)

        # Large-file turn: one 300 MB file, same-size 4 KB edit. The
        # fingerprint changes at equal len+mode, forcing hash compares
        # against the stored blob identity.
        ws_big = os.path.join(base, "ws_big")
        os.makedirs(ws_big)
        chunk = b"denebench" * (1024 * 1024 // 9 + 1)
        with open(os.path.join(ws_big, "big.bin"), "wb") as fh:
            for _ in range(300):
                fh.write(chunk[:1024 * 1024])
        run_env = env
        subprocess.run([DENE, "checkpoint", "create", "bigbase"], cwd=ws_big,
                       env=run_env, check=True, capture_output=True)
        big_times = []
        for i in range(2):
            with open(os.path.join(ws_big, "big.bin"), "r+b") as fh:
                fh.seek(100 * 1024 * 1024 + i * 4096)
                fh.write(b"Z" * 4096)
            start = time.perf_counter()
            subprocess.run([DENE, "checkpoint", "create", f"bigedit{i}"],
                           cwd=ws_big, env=run_env, check=True, capture_output=True)
            big_times.append(time.perf_counter() - start)
        results["checkpoint_large_edit_s"] = statistics.median(big_times)

        # Turn steady state via the hook protocol: a session checkpoint
        # plus 25 one-line turns; once the keep-20 prune engages every
        # turn pays a chain rebase. Median of turns 21-25.
        def hook(event):
            payload = json.dumps({"hook_event_name": event,
                                  "session_id": "bench1", "cwd": ws})
            subprocess.run([DENE, "hook", "claude"], input=payload, cwd=ws,
                           env=env, check=True, capture_output=True, text=True)
        hook("SessionStart")
        turn_times = []
        for i in range(25):
            with open(os.path.join(ws, "pkg000", "f000.txt"), "a") as fh:
                fh.write(f"turn{i}\n")
            start = time.perf_counter()
            hook("UserPromptSubmit")
            turn_times.append(time.perf_counter() - start)
        results["turn_steady_s"] = statistics.median(turn_times[20:25])

        for key, value in results.items():
            print(f"{key}={value:.3f}" if isinstance(value, float) else f"{key}={value}")
        print()
        print("| scenario | seconds |")
        print("|---|---|")
        for key, value in results.items():
            if key.endswith("_s"):
                print(f"| {key[:-2]} | {value:.3f} |")
        print(f"| store manifests | {results['store_manifest_mb']} MB |")
        print(f"| store blob contents (logical) | {results['store_blob_mb']} MB |")
        print(f"| store logical (du) | {results['store_logical_mb']} MB |")
        print(f"| first checkpoint actual disk | {results['checkpoint_first_disk_mb']} MB |")
        print(f"| store files | {results['store_files']} |")
        print()

        if args.check:
            failed = {k: v for k, v in CEILINGS.items() if results.get(k, 0) > v}
            if failed:
                for key, ceiling in failed.items():
                    print(f"REGRESSION {key}={results[key]} > {ceiling}")
                sys.exit(1)
            print("bench --check: within ceilings")
    finally:
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    main()
PY
