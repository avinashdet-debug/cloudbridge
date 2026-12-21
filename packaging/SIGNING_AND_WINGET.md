# Windows release checklist

The files in packaging/winget are historical templates. Do not submit them directly.
The signing job generates the winget-review artifact using the current version
and verified installer's SHA-256. After publication, compare the public installer
hash with that artifact. Run `winget validate --manifest winget-review`, then
review and submit the manifests separately if approved.

## Windows release signing


[SignPath Foundation](https://signpath.org/) requires approval for the project.
Configure its GitHub integration for this repository and a `release-signing`
policy that accepts both ZIP inputs. The first contains `standard.exe` and
`torrent.exe`. The second contains the Inno Setup installer. Each executable
needs an Authenticode signature with a trusted timestamp.

Set the Actions secrets `SIGNPATH_API_TOKEN` and `SIGNPATH_ORGANIZATION_ID`.
The Actions variable `SIGNPATH_PROJECT_SLUG` defaults to `cloudbridge`.
Manual builds on main test the application without publishing.
The workflow submits artifact IDs from the current build and verifies both
applications before building and signing the installer.

Without both secrets, ordinary pushes run unsigned build tests and report
a skipped signing job. Version tags fail if signing is
unavailable. A tag can publish only the verified Windows artifact, after
the Linux and macOS builds pass. Never distribute the unsigned staging files.
Use the installer checksum from the signed release for a new WinGet submission.
