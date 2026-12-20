# Building and releasing tracr

The first distribution is a **draft prerelease** for public repository
`BasedCodeDev/tracr`. It is a browse-and-resume preview, not completion of the
original relocation goal. No workflow publishes a draft automatically.

## Repository and authentication setup

Git is installed and already uses `Sebastiaan Fehr <seb@actuator.digital>`.
The managed workspace exposes an empty, read-only `.git`; do not initialize over
it or discard real history. Run the following from a normal terminal in the real,
writable checkout. If no checkout exists, clone the existing remote into a new
writable directory and copy the project changes there. Only initialize a new Git
repository if both local history and the remote are confirmed absent.

```sh
gh auth login --hostname github.com --git-protocol https --web
gh auth setup-git --hostname github.com
gh auth status
git rev-parse --show-toplevel
git status --short
git remote -v
gh repo view BasedCodeDev/tracr
```

Authentication failure is not evidence that a repository does not exist. Once
authenticated, reuse an existing repository, history, and default branch. For a
confirmed new project only, use `git init -b main` in the writable source checkout,
then `gh repo create BasedCodeDev/tracr --public --source . --remote origin`
without `--push`. For an existing repository lacking an origin, add
`https://github.com/BasedCodeDev/tracr.git`; never overwrite a different origin.

Before committing or pushing, review `git ls-files`, `git status --short`, and
`git diff --cached`. Stage explicit project paths, not the whole directory.
Exclude `.aws`, `.codex`, `.agents`, credentials, caches, compiled binaries, and
raw session/terminal evidence. Ignore rules do not untrack existing files.
Preserve the curated synthetic validation summaries. Run
`./scripts/publish-preflight.sh` to check Git metadata access, identity, account,
origin, remote access, and tracked local-only directories. This command is
read-only and does not replace the staged-content review. Inspect all staged content,
commit it, and push the existing branch (or `main` for a new repository).

## Native builds

Requires Python 3.11+, binutils, the exact Rust version in `rust-toolchain.toml`,
the matching Rust musl target, and `musl-gcc`. On Ubuntu install `musl-tools` and
`binutils`. Build each architecture on a matching native machine; packaging runs
the binary and terminal tests, so cross-compilation alone is insufficient.

```sh
rustup show
rustup target add x86_64-unknown-linux-musl
rustup component add rust-docs
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=musl-gcc \
  ./scripts/release.sh build --target x86_64-unknown-linux-musl --output dist/x86_64
```

On x64 Windows with Visual Studio C++ Build Tools, build and test the Windows bundle in PowerShell:

```powershell
rustup component add rust-docs
python -X utf8 scripts/release.py build --target x86_64-pc-windows-msvc --output target/windows-release
.\install.ps1 -ReleaseDirectory .\target\windows-release
```

The Windows job verifies the PE architecture, version, fixture inventory, ConPTY launch and installer before assembly.
Update each installer's preview pin when the corresponding asset is available. Linux and Windows select v0.8.1.
The first Windows preview targets v0.8.1.

For ARM64 substitute `aarch64-unknown-linux-musl` and
`CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER`. Use a fresh output directory;
existing outputs are not overwritten. `--offline` forbids dependency fetching.
`TRACR_TOOLCHAIN=stable` is permitted only when that installed toolchain's reported
version exactly matches the pin. Release packaging never chooses a different
Rust version as a fallback.

Packaging validates architecture, version, fixture inventory and native terminal behavior. Linux binaries also undergo static linkage checks. It includes verbatim dependency license texts from the
resolved Cargo graph (a superset including test dependencies). Missing license
texts fail packaging and require review. Rust standard-library and Ubuntu musl
copyright notices are also included; local packaging expects their installed
documentation, as provided by the CI prerequisite steps. Target artifacts contain their own
checksums. Assembly verifies every target before producing the combined SHA256SUMS.

## Draft workflow

1. Update the Cargo version, lockfile and release notes. Each installer pins a specific preview tag. Advance a platform's default when its verified assets are available.
2. Build and test the Linux x86_64 and ARM64 musl binaries and the Windows x64 MSVC binary on their native runners.
3. Commit the release changes, create an annotated `v0.1.0` tag for the first
   preview, and push that tag. The workflow also accepts manual dispatch with an
   existing version tag; it resolves the tag to a commit before building.
4. The workflow creates or refreshes a draft prerelease after all builds pass.
   A version mismatch, failed check, missing artifact, checksum mismatch, or
   existing published release blocks the job. Reruns replace assets only in drafts.
5. Download assets with `gh release download v0.1.0 --repo BasedCodeDev/tracr
   --dir /tmp/tracr-release-review` (choose a new directory), and run
   `sha256sum -c SHA256SUMS` there. Install the native binary to a temporary bin
   directory with mode 755; confirm `--version`, fixture listing, and terminal use.
   Alternatively run `./scripts/release.sh verify --target x86_64-unknown-linux-musl
   --input /tmp/tracr-release-review` from the matching release checkout. This
   checks all checksums and exercises a temporary installation without changing
   your PATH. The draft job runs this check after artifact download too.
6. Before publishing, run the existing real-Codex helper against the downloaded
   x86_64 release binary in a normal terminal:

```sh
python3 tests/fixtures/app-server/real_check.py \
  /absolute/path/to/downloaded/tracr-linux-x86_64 /absolute/path/to/codex
```

Make the downloaded binary executable first. Require all phases to pass for both
history formats. Record results for this release artifact; earlier debug-binary
acceptance is supporting evidence, not a substitute. No inference or real home is
used. ARM64 real-Codex coverage remains explicitly unverified until run there.

Review the draft notes and assets, then publish deliberately through GitHub or
`gh release edit v0.1.0 --repo BasedCodeDev/tracr --draft=false --prerelease`.
Do not edit assets on a published release; ship a new version for corrections.
No crates.io, AUR, Homebrew, mise registry, or automatic updater integration is
part of this slice.

## Publishing setup status

The public repository and HTTPS Git authentication are configured. The v0.1.0
prerelease is published with both Linux musl assets. Both native build jobs,
downloaded-asset verification, and x86_64 real-Codex acceptance passed. See
the historical v0.1.0 evidence in Git history. ARM64 real-Codex acceptance is not
claimed.

The first draft job exposed a missing prerequisite: its folder tests also run
`dev.sh` offline. The corrected workflow builds the development binary with locked
dependencies before that check. It was dispatched from main for the unchanged
v0.1.0 source tag; no tag was moved. The final x86_64 asset matches the tested
binary byte-for-byte.

## One-command installer

The public entrypoint is `install.sh` on `main`, served by raw.githubusercontent.com.
It supports POSIX sh on Linux x86_64 and ARM64, downloads the selected release's
binary and license notices, and verifies each against that release's SHA256SUMS.
It checks the binary version before replacing an existing installation via a
same-directory rename. No Rust, GitHub CLI, root access, or shell-profile edits
are needed. `TRACR_VERSION` selects a published `vMAJOR.MINOR.PATCH` tag;
`TRACR_INSTALL_DIR` overrides the default `~/.local/bin`. Notices use
`${XDG_DATA_HOME:-$HOME/.local/share}/tracr`.

Tests execute the installer through sh stdin with isolated homes and stubbed curl,
cover both architecture aliases, unsupported systems, custom directories,
unavailable releases, checksum failures, version mismatches and cleanup. Before
publishing a release, also run the installer against the actual published assets
in a temporary home; stubbed-download tests do not establish release availability.

## v0.2.0 publication

The v0.2.0 preview includes folder-first startup, remembered folders, interactive
session creation, modal search, exact-folder session lists, and clearer focus
borders. Both native Linux build/test jobs and the draft installation checks
passed in [the release workflow](https://github.com/BasedCodeDev/tracr/actions/runs/43438437027).
The downloaded x86_64 release binary passed isolated real-Codex 0.167.2 checks
for legacy resume, paginated resume, and new-session creation, including terminal
return and daemon cleanup. See the historical v0.2.0 evidence in Git history.
ARM64 real-Codex acceptance remains unverified. The v0.1.0 release is unchanged.
