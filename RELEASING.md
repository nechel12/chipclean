# Making a Windows release

This release workflow is manually dispatched from the protected `main` branch after review. On commits containing the new workflow, pushing a tag does not publish a release. Historical commits still contain the former tag-push publisher: do **not** create fresh version tags on pre-migration history. Repository rules restrict creation of `v*` tags to the owner and prohibit updating or deleting them, including by the owner. Do not publish while data-loss bugs, redistribution permission for bundled data or required Windows tests remain unresolved.

## Prepare the version

1. Use a pull request to update the ChipClean package version in both `Cargo.toml` and `Cargo.lock`. Move the corresponding entries out of **Unreleased** in [CHANGELOG.md](CHANGELOG.md). Review licenses and any required notices for data, fonts and other bundled material. Regenerate the Windows native dependency graph record and notice after Cargo.toml or Cargo.lock changes.
2. Let Windows CI, dependency checks and code scanning finish on the reviewed change. Do not count skipped or unavailable checks as a pass. Merge the reviewed commit into `main`.
3. Tag that exact reviewed commit from the current `main` history, including the updated manually dispatched release workflow, with the release signing key. Use an annotated SSH signature. A version must match the `vMAJOR.MINOR.PATCH` form, optionally with a prerelease suffix such as `-rc.1`; it must agree with Cargo. Do not move an existing release tag.

Example for the **new** version you have actually prepared (replace placeholders):

```sh
git -c gpg.format=ssh -c user.signingkey=<path-to-your-signing-key> tag -s vX.Y.Z <reviewed-commit> -m "ChipClean X.Y.Z"
git push origin refs/tags/vX.Y.Z
```

The signing key stays on the maintainer's machine. The release public key is in [docs/chipclean-release.pub](docs/chipclean-release.pub). Verify it against a known trusted copy or fingerprint before trusting tags. For the existing signing key, the public fingerprint is `SHA256:bmmJBVAhta2hB21rZMya+ErsKYmR9Dqppb6QomIdcFs`.

## Verify a tag yourself

From a trusted checkout, in Git Bash or a POSIX shell:

```sh
signers=$(mktemp)
printf 'chipclean-release %s\n' "$(cat docs/chipclean-release.pub)" > "$signers"
git -c gpg.format=ssh -c gpg.ssh.allowedSignersFile="$signers" verify-tag v0.1.1
status=$?
rm -f -- "$signers"
test "$status" -eq 0
```

A valid historical signature is not proof of version consistency: v0.1.1 was signed, but its Cargo metadata still says 0.1.0. The new release gate rejects that mismatch on future tags. Tag protection and the integrity of the trusted key on `main` matter independently of this check.

## Publish and check

In **Actions → Release → Run workflow**, select **main** and enter the signed tag. The verification job checks the annotation, signer from the release workflow's immutable dispatch commit, ancestry to that same commit and Cargo versions before building; it does not execute code from the tag. The signed commit is then tested and built on Windows x64, checked on the declared minimum Rust toolchain (1.95.0), and the normal and build dependencies for its Windows x64 target are audited using the policy from the immutable dispatch commit, not an earlier version of the script from the source tag. The complete lockfile, including other targets and test-only dependencies, remains visible in the report. Only the final publishing job receives write permission. It rechecks the tag object and checksum before creating the release. A prerelease tag produces a GitHub **Pre-release**.

Before packaging, Windows CI regenerates and compares the [third-party notices](docs/third-party/README.md) using the exact locked dependency graph and verified crate archives. It refuses to package stale notices. The principal release download is `chipclean-windows-x64.zip`, containing `chipclean-x64.exe`, `LICENSE.txt` and `THIRD_PARTY_NOTICES.txt`. All three files are also available individually. The archive uses fixed metadata and no compression for reproducibility given the same binary and license bytes; this does not assert a reproducible Rust executable build. `SHA256SUMS.txt` covers the ZIP and all three separate files. The publishing job uses the immutable dispatch commit's verifier, checks the exact file list, hashes and ZIP contents without extracting or running the application, and compares both license files with the signed source commit. A regular CI run provides the same package as a short-lived Actions artifact; it is **not** a published release.

Download the new release assets and compare the entire SHA-256 from PowerShell:

```powershell
Get-FileHash .\chipclean-windows-x64.zip -Algorithm SHA256
```

The checksum checks the published download. The source tag signature is not an Authenticode signature on the Windows executable.
