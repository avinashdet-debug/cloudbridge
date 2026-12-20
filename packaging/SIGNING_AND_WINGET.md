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
     `manifests/a/AvinashV/CloudBridge/0.7.0/`
   - Commit and open a Pull Request titled:
     `New package: AvinashV.CloudBridge version 0.7.0`
3. Once merged, users can install and update via:
   ```powershell
   winget install AvinashV.CloudBridge
   ```

*(Update `PackageVersion`, `InstallerUrl`, and `InstallerSha256` whenever cutting a new release tag.)*

---

## 2. Free Open-Source Code Signing via SignPath Foundation

SignPath Foundation offers free Authenticode code signing for approved open-source projects (removes Windows SmartScreen warnings).

### Steps
1. Apply at [https://signpath.org/](https://signpath.org/) using your public MIT repository:
   `https://github.com/avinashdet-debug/cloudbridge`
2. Once approved, create a `release-signing` policy linked to this GitHub repo.
3. Add these repository **Secrets** under GitHub → Settings → Secrets and variables → Actions:
   - `SIGNPATH_API_TOKEN`
   - `SIGNPATH_ORGANIZATION_ID`
4. Optional repository **Variable**:
   - `SIGNPATH_PROJECT_SLUG` (defaults to `cloudbridge`)
5. Run the **SignPath Release Signing** workflow (`.github/workflows/signpath-release.yml`) with the build artifact ID from `Build & Release Binaries`.

*(Until SignPath secrets are added, the signing workflow safely skips without breaking CI.)*
