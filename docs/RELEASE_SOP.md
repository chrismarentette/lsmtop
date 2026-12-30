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
2. Build the masked orphan `publish` snapshot + annotated tag via
   `tools/build_publish.py` (preserves `.github/workflows/ci.yml`, excludes
   `*.py`, `*.pyc`, `hooks/`, `tools/traces/`, masks house tokens, and verifies
   `hooks/pre-push`):
   ```sh
   python3 tools/build_publish.py vX.Y.Z
   ```
3. Push the masked `publish` branch to `origin/main` and push the tag:
   ```sh
   git push origin publish:main --force-with-lease=main:refs/tags/vPREV^{}
   git push origin vX.Y.Z
   ```
4. **Publish the GitHub Release in the same step as the tag push** (house rule:
   a bare tag push is NOT a GitHub Release — never leave the Releases page or the
   `Latest` badge lagging behind the git tags):
   ```sh
   gh release create vX.Y.Z --repo chrismarentette/lsmtop --verify-tag \
     --title "vX.Y.Z — <summary>" --notes "<CHANGELOG section>" --latest
   ```
5. Verify the public remote immediately: `git ls-remote origin`,
   `gh release view vX.Y.Z` (exists, non-draft, tag `vX.Y.Z`), and GitHub
   `/languages` shows no Python.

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
4. **Atomic lockstep check (mandatory before reporting any release complete):**
   run from `bench:~/work/lsmtop`; set `PUBLIC=1` when `origin` was pushed.
   Confirms manifest/CHANGELOG/`publish` version parity, tag == `publish` tip,
   `origin` tag matches `publish`, the GitHub Release exists (non-draft,
   `--latest` when newest) via `gh release view`, and identical runtime `md5sum`s:
   ```sh
   VER=$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)
   CHG=$(awk '/^## v/{sub(/^## v/,""); sub(/ .*/,""); print; exit}' CHANGELOG.md)
   PUB=$(git show publish:Cargo.toml | awk -F'"' '/^version =/{print $2; exit}')
   TAG_SHA=$(git rev-parse "v${VER}^{}")
   PUB_SHA=$(git rev-parse publish)
   MAIN_SHA=$(git rev-parse main)
   N1_SHA=$(ssh host-a 'cd ~/lsmtop && git rev-parse HEAD')
   test "$VER" = "$CHG" -a "$VER" = "$PUB" -a "$TAG_SHA" = "$PUB_SHA" -a "$MAIN_SHA" = "$N1_SHA" || { echo "LOCKSTEP FAIL: ver=$VER chg=$CHG pub=$PUB tag=$TAG_SHA pub_sha=$PUB_SHA main=$MAIN_SHA n1=$N1_SHA"; exit 1; }
   if [ "${PUBLIC:-0}" = "1" ]; then
     REM_SHA=$(git ls-remote origin "refs/tags/v${VER}^{}" | awk '{print $1}')
     test "$REM_SHA" = "$PUB_SHA" || { echo "ORIGIN LOCKSTEP FAIL: rem=$REM_SHA pub=$PUB_SHA"; exit 1; }
     gh release view "v${VER}" --repo chrismarentette/lsmtop --json isDraft,tagName --jq 'select(.isDraft == false and .tagName == "v'"${VER}"'") | .tagName' | grep -qx "v${VER}" || { echo "GITHUB RELEASE MISSING/DRAFT: v${VER}"; exit 1; }
   fi
   M3=$(md5sum target/release/lsmtop | awk '{print $1}')
   M1=$(ssh host-a 'md5sum ~/lsmtop/target/release/lsmtop' | awk '{print $1}')
   M2=$(ssh host-b 'md5sum ~/lsmtop/target/release/lsmtop' | awk '{print $1}')
   test "$M3" = "$M1" -a "$M3" = "$M2" || { echo "MD5 MISMATCH: n3=$M3 n1=$M1 n2=$M2"; exit 1; }
   echo "LOCKSTEP PASS: v$VER md5=$M3"
   ```
