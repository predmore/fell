# Releasing Fell

Use SemVer and keep the major version at `0` until v1. From a clean, up-to-date `main`, update `[workspace.package].version` and the workspace path dependency versions in `Cargo.toml`. Refresh `Cargo.lock` with `cargo check --workspace`, update `CHANGELOG.md`, and land those changes on `main` before tagging.

Tag the release commit and push the tag. For example, with workspace version `0.1.0`:

```sh
git tag -a v0.1.0 -m 'Fell 0.1.0'
git push origin v0.1.0
```

Use a tag such as `v0.1.0-rc.1` for a release candidate and keep the workspace version at `0.1.0`. The tag suffix appears in the assets and build version. GitHub marks the release as a prerelease and leaves the latest stable release in place.

The **Linux release** workflow builds and tests both architectures on native Ubuntu runners. It smoke-tests the tarball and AppImage on a clean Arch installation with `webkit2gtk-4.1` installed. On the same runner it repackages the tarball as an Arch package with [`packaging/arch/package.sh`](../packaging/arch/package.sh), then runs the [Arch release checks](../packaging/arch/README.md#release-checks) in a clean Arch container. These cover a launcher start, matching `fell mcp --version`, and profile-keeping upgrades from the latest release. The publish job signs the packages, builds the `[fell]` pacman repository, verifies both, and attaches the packages and signatures to the release. A stable tag then deploys the repository to GitHub Pages. Release candidates get packages but leave the repository alone. The GitHub Release includes generated notes from merged PRs, starting at the previous stable tag on the first-parent history. Candidate tags leave that starting point unchanged. The build version uses the first 12 characters of the commit SHA and its UTC committer date.

## Changelog

Update `CHANGELOG.md` in the release preparation PR. Refresh the list of merged PRs from the previous stable tag through the commit you plan to release.

```sh
git fetch --tags origin
previous=$(packaging/linux/release.sh notes-base) &&
  git log --first-parent --reverse --format='- %s' "$previous..HEAD"
```

Review the PRs in that range for changes users will notice, including upgrades and behavior changes. Write each entry in user-facing terms, cite the merged PR, and group follow-ups that affect the same behavior. Keep entries under **Unreleased** while preparing a release candidate. When preparing the stable release, move them to the new version heading and leave older sections intact. GitHub's generated PR list covers the same stable-to-release range.

## Signing key and Pages

The packages and the repository database are signed with the key in [`packaging/arch/fell.asc`](../packaging/arch/fell.asc). The publish job reads its secret half from the `FELL_PACMAN_SIGNING_KEY` Actions secret, as an armored, passphrase-free secret key. It refuses to sign if that key's fingerprint differs from the committed public key. The fingerprint also appears in the Arch install guide. Keep an offline copy of the secret key: without it, every user must trust a new key.

To create the key and secret once:

```sh
export GNUPGHOME=$(mktemp -d)
gpg --batch --passphrase '' --quick-gen-key 'Fell releases <releases@fell.invalid>' ed25519 sign never
gpg --armor --export > packaging/arch/fell.asc
gpg --armor --export-secret-keys | gh secret set FELL_PACMAN_SIGNING_KEY --repo predmore/fell
gpg --armor --export-secret-keys > fell-pacman-signing-key.asc  # store offline, then delete
```

GitHub Pages must use **GitHub Actions** as its source (Settings → Pages). The `github-pages` environment must allow deployments from `v*` tags as well as `main` (Settings → Environments → github-pages → Deployment branches and tags).

## Dry run

A pull request that changes the release workflow or the packaging scripts builds a candidate from the branch’s workspace version. It uploads both architectures and skips publication. Instead of the release key, the assemble job signs a copy of the packages with a throwaway key. It then builds and verifies the repository with the same `packaging/arch/publish.sh`.

Use **Run workflow** on **Linux release** and enter the stable or candidate tag whose base version matches the selected branch's workspace version. To rehearse a future version, use a temporary branch with that version in its workspace manifest, path dependencies and lockfile. The workflow can build `v0.1.0-rc.1` before any tag exists. Download the combined `fell-0.1.0-rc.1-release` Actions artifact for the six packages and `SHA256SUMS`. The `arch-check-<arch>` artifacts hold screenshots from each launch in the Arch checks. The manual run uses read-only repository permissions and skips the publish job.

To check the plan locally, run `packaging/linux/release.sh plan v0.1.0-rc.1`. To build the matching assets locally on each architecture, install `curl`, `file`, and `squashfs-tools` alongside the Rust build dependencies. Export `FELL_RELEASE_VERSION=0.1.0-rc.1`, run `cargo build --release --locked -p fell`, then run `packaging/linux/package.sh`. On Arch, run `packaging/arch/package.sh dist/fell-0.1.0-rc.1-$(uname -m)-linux.tar.gz dist` as root, preferably in a clean container, to build the pacman package. Then run `packaging/arch/check.sh` with the package, the tarball and an evidence directory for the release checks. Copy all six assets into one directory and run `packaging/linux/release.sh assemble 0.1.0-rc.1 PATH` to write and verify the checksum manifest.

## Asset names

Every release has `fell-<version>-<arch>-linux.tar.gz`, `fell-<version>-<arch>.AppImage`, `fell-<pkgver>-1-<arch>.pkg.tar.zst` with its `.sig`, `fell.asc` (the signing key), and `SHA256SUMS`. The architecture is `x86_64` or `aarch64`. `<pkgver>` is the version with `-rc.N` written as `rcN`, so `0.1.0-rc.1` becomes `0.1.0rc1`. `packaging/linux/release.sh pkgfile VERSION ARCH` prints the package name. `SHA256SUMS` lists the tarballs, AppImages and packages. The signatures are checked against `fell.asc` instead. For scripts, resolve the latest stable tag with `gh release view --repo predmore/fell --json tagName --jq .tagName` and strip the leading `v` for the asset name. Fetch an exact URL with `https://github.com/predmore/fell/releases/download/<tag>/<asset>`. Use the explicit candidate tag for prereleases.

The pacman repository lives at `https://predmore.github.io/fell/pacman/<arch>/`. It holds `fell.db`, `fell.files`, their `.sig` files, and the latest stable package with its signature.
