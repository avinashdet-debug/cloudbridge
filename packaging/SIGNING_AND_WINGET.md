# Code Signing (SignPath) & WinGet Submission Guide

## 1. Submit CloudBridge to WinGet (`microsoft/winget-pkgs`)

Ready-to-submit **WinGet v1.9.0** manifests are located in `packaging/winget/`:
- `AvinashV.CloudBridge.yaml`
- `AvinashV.CloudBridge.installer.yaml`
- `AvinashV.CloudBridge.locale.en-US.yaml`

### Steps
1. Validate the manifests locally on Windows:
   ```powershell
   winget validate --manifest packaging\winget
   ```
2. Install WinGet Create (`winget install Microsoft.WingetCreate`) or open a PR manually:
   - Fork `https://github.com/microsoft/winget-pkgs`
   - Copy `packaging/winget/*.yaml` into:
     `manifests/a/AvinashV/CloudBridge/0.9.1/`
   - Commit and open a Pull Request titled:
     `New package: AvinashV.CloudBridge version 0.9.1`
3. Once merged, users can install and update via:
   ```powershell
   winget install AvinashV.CloudBridge
   ```

*(Update `PackageVersion`, `InstallerUrl`, and `InstallerSha256` whenever cutting a new release tag.)*

---

## 2. Windows release signing

[SignPath Foundation](https://signpath.org/) requires approval for the project.
Configure its GitHub integration for this repository and a `release-signing`
policy that accepts both ZIP inputs. The first contains `standard.exe` and
`torrent.exe`. The second contains the Inno Setup installer. Each executable
needs an Authenticode signature with a trusted timestamp.

Set the Actions secrets `SIGNPATH_API_TOKEN` and `SIGNPATH_ORGANIZATION_ID`.
The Actions variable `SIGNPATH_PROJECT_SLUG` defaults to `cloudbridge`.
Use **Build & Release Binaries** on the intended main commit to rehearse signing.
The workflow submits artifact IDs from the current build and verifies both
applications before building and signing the installer.

Without both secrets, ordinary pushes run unsigned build tests and report
a skipped signing job. Manual builds and version tags fail if signing is
unavailable. A tag can publish only the verified Windows artifact, after
the Linux and macOS builds pass. Never distribute the unsigned staging files.
Use the installer checksum from the signed release for a new WinGet submission.
