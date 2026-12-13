# Verification & Release SOP

Standard operating procedure for verifying changes, cutting a tagged release,
and updating runtime hosts for `lsmtop`.

## 1. Pre-commit & Verification Gates

Run all stages on the build host before tagging or shipping:

1. **Unit & integration suite** (offline-safe):
   ```sh
   cargo test --offline
   ```
   - New behavior or bug fixes require dedicated regression tests in unit tests
     or `tests/`.
   - Snapshot (`tests/snapshots/`) or golden (`tests/fixtures/engine_golden.json`)
     updates are permitted only for intentional telemetry/UI law changes and must
     be inspected line-by-line before committing.
2. **Strict lint & all targets**:
   ```sh
   cargo clippy --all-targets -- -D warnings
   ```
   - Keep MSRV `1.77` compatibility (avoid post-1.77 std methods such as
     `Option::is_none_or`).
3. **Release binary**:
   ```sh
   cargo build --release --offline
   ```
4. **Deterministic replay gate** (on `bench`, replaces disruptive live-slot polling):
   ```sh
   python3 tools/replay_gate.py \
     --trace tools/traces/host-b-strix.jsonl \
     --trace tools/traces/host-a-rtx4060-prefill.jsonl
   ```
   - Replays passively captured `llama.cpp` + `unbiased-strata` sessions against
     `lsmtop --headless`, verifying journal/rate parity, prefill-never-GEN, GPU/MEM
     probes, and the `<= 0.5%` CPU budget with zero contention on live servers.
   - Capture fresh traces passively anytime via `tools/capture_session.py`.
5. **Coverage gate** (optional full check; see `docs/release-gate.md`):
   ```sh
   scripts/release-gate.sh --pty-coverage
   ```

## 2. Version Bump & Local `main` Commit

1. Update `version = "X.Y.Z"` in `Cargo.toml`.
2. Refresh `Cargo.lock` and verify the release build (`cargo build --release --offline`).
3. Prepend release notes for `## vX.Y.Z — YYYY-MM-DD` to `CHANGELOG.md`.
4. Re-run `cargo test --offline` and `cargo clippy --all-targets -- -D warnings`
   after the version bump so `Cargo.lock` and tests match cleanly.
5. Commit changes to local `main`.

## 3. Publish (`publish` Orphan Snapshot + Annotated Tag)

The public remote carries a single masked orphan snapshot per release without
dev-only tooling (`*.py`, `hooks/`) or private environment strings, enforced by
`hooks/pre-push`:

1. Verify `git ls-tree -r --name-only main` contains no unintended files and
   that `hooks/pre-push` passes against the filtered tree.
2. Build a clean orphan tree from `main` excluding `*.py`, `hooks/`, and `tools/traces/`:
   ```sh
   git read-tree --empty
   git ls-tree -r --full-tree main | grep -vE '(\.(py|pyc)$|[[:space:]](hooks|tools/traces)/)' | git update-index --index-info
   TREE=$(git write-tree)
   NEW=$(git commit-tree "$TREE" -m "vX.Y.Z — release snapshot")
   git read-tree --reset HEAD
   git branch -f publish "$NEW"
   git tag -fa vX.Y.Z publish -m "lsmtop vX.Y.Z"
   ```
3. Push the masked `publish` branch to `origin/main` and push the tag:
   ```sh
   git push origin publish:main --force-with-lease=main:refs/tags/vPREV^{}
   git push origin vX.Y.Z
   ```

## 4. Runtime Deployment & Verification

1. Stage the release binary (`target/release/lsmtop`) onto each runtime host
   via a temporary filename and atomic `mv -f` so running `lsmtop` processes
   do not hit `ETXTBSY`:
   ```sh
   scp target/release/lsmtop <host>:~/lsmtop/target/release/lsmtop.new
   ssh <host> 'mv -f ~/lsmtop/target/release/lsmtop.new ~/lsmtop/target/release/lsmtop'
   ```
2. Sync git-backed runtime checkouts onto `main` (`git fetch && git reset --hard`)
   and refresh source files on archive-only runtime hosts.
3. Verify the release binary `md5sum` and `lsmtop --version` match across the
   build host and all runtime hosts before signaling ready to reload.
