# winget manifests

The manifests for Focal's listing in the Windows Package Manager, `EvansElabo.Focal`, laid out as in [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs). They're a copy: the listing itself lives in that repository. New versions are submitted with `wingetcreate update` (see [docs/releasing.md](../../docs/releasing.md#winget)), which builds on the manifests already there, so this folder doesn't need a new version each release.

To check a manifest on Windows: `winget validate --manifest <folder>`. To try installing from one, turn on local manifests once in an administrator terminal (`winget settings --enable LocalManifestFiles`), then run `winget install --manifest <folder>`.
