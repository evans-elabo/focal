# Releasing a download

`scripts/release.sh` makes `dist/Focal.dmg`, the file people download from the GitHub releases page. It contains one app for Apple silicon and Intel Macs. The app is signed with a Developer ID certificate, notarized by Apple and stapled, and the disk image is too. macOS then opens it without a Gatekeeper warning. This is for distributing outside the App Store; it needs no App Store review.

## One-time setup

You need two things from an Apple Developer Program membership. An individual membership works. Only the membership's Account Holder can create a Developer ID certificate.

Apps signed this way show the certificate owner's name (and team ID) as the developer, and the owner is answerable to Apple for what is signed with it. Treat both files below like passwords: never commit them (`.gitignore` already ignores `*.p12` and `*.p8`) and don't send them over a channel that keeps copies.

### 1. The Developer ID Application certificate (a .p12 file)

The Account Holder creates it in Xcode (Settings › Accounts › the team › Manage Certificates › + › Developer ID Application). They then export it from Keychain Access with its private key (right-click the "Developer ID Application: …" certificate › Export, as a .p12 with a password).

On the Mac that builds releases, double-click the .p12 and enter its password, or run:

    security import Focal.p12 -k ~/Library/Keychains/login.keychain-db -T /usr/bin/codesign

`security find-identity -v -p codesigning` should now list "Developer ID Application: Name (TEAMID)".

### 2. Notarization credentials

An App Store Connect API key is best: it can be revoked on its own, and nobody shares an Apple ID password. In App Store Connect, under Users and Access › Integrations › App Store Connect API, the Account Holder creates a Team Key with the Developer role. Download the `AuthKey_XXXXXXXXXX.p8` file (it can be downloaded only once), and note the Key ID and the Issuer ID shown above the keys. Then save them in your keychain under the profile name the script uses:

    xcrun notarytool store-credentials focal-notary --key AuthKey_XXXXXXXXXX.p8 --key-id XXXXXXXXXX --issuer <issuer-uuid>

Alternatively, use an Apple ID with an app-specific password (made at account.apple.com) and the team ID:

    xcrun notarytool store-credentials focal-notary --apple-id <apple-id> --team-id <team-id>

After this the .p8 file isn't needed on disk; keep it somewhere safe or delete it.

### 3. The update signing key

Focal installs an update only if it is signed with this key, as well as with the Developer ID (ADR-036). Make it once, on the Mac that builds releases:

    scripts/fetch-sparkle.sh            # prints the folder, e.g. target/sparkle/2.10.1
    target/sparkle/2.10.1/bin/generate_keys

`generate_keys` keeps the private key in your login keychain and prints the public key. Put the public key, alone, in `packaging/sparkle-public-key.txt` and commit it: every build carries it. Then back up the private key, outside the repo, with the other release keys:

    target/sparkle/2.10.1/bin/generate_keys -x ~/focal-keys/sparkle-private-key

Losing it would mean no installed Focal accepts another update, so keep that backup. On another Mac, import it with `generate_keys -f <file>`. `release.sh` checks that the key in the keychain matches the committed public key before it builds anything.

## Making a release

Everything for a release goes in **one pull request**, and it is merged only **after** the release is published. Merging deploys the site, so a changelog entry or feed item on `main` before the files are out would offer people an update they can't download yet.

1. **The release PR**, on a branch such as `release/1.2.3`:
   - the version in `Cargo.toml` (and `Cargo.lock`);
   - the release in the site's changelog, `site/changelog.html`: a new `<article class="release is-current">` at the top of the list (copy the one below it, then take `is-current` off that one and hide its "Current" badge), a line in the side card's Releases list, and the new version in the intro, the side card, the footer and the home page's download button. The update window's notes come from this entry, leaving out lines that start "On Windows" for the Mac and "On the Mac" for Windows, so write it for the people updating;
   - anything in the README or the site that the release makes untrue.

   Push it and open the PR, but don't merge it yet.
2. **Tag the PR's head commit**, not `main`: `git tag v1.2.3` on the release branch, and push the tag.
3. Run `./scripts/release.sh` at the tag. It checks the certificate and the credentials, builds the universal app with the hardened runtime and a secure timestamp, and checks the signature. It then sends the app to Apple and staples the ticket. Finally it builds the disk image, signs it, notarizes and staples that too, and checks both the way Gatekeeper will. Last, it signs the disk image with the update key, into `dist/Focal.dmg.sparkle`. Each notarization usually takes a few minutes.
4. Try it as a downloader would: open `dist/Focal.dmg`, drag Focal to Applications and start it. `spctl -a -vv /Applications/Focal.app` should say `source=Notarized Developer ID`.
5. Create the release as a draft, keeping the file name `Focal.dmg`:

       gh release create v1.2.3 dist/Focal.dmg dist/Focal.dmg.sha256 --draft --verify-tag --title "Focal 1.2.3" --notes-file notes.md

   On Windows, build the installer at the same tag (below), upload `Focal-Setup.exe` and `Focal-Setup.exe.sha256` to the draft, then publish it as the latest release. The download links then always point at the newest release:
   https://github.com/ellaboevans/focal/releases/latest/download/Focal.dmg
6. **The update feeds**, on the Mac, on the release branch:

       scripts/add-to-appcast.py 1.2.3

   For the Mac, it checks that the `Focal.dmg` on GitHub is the one in `dist/` and adds the release to `site/appcast/macos.xml`. For Windows, it downloads `Focal-Setup.exe` from the release, checks it against `Focal-Setup.exe.sha256`, signs it with the update key in your keychain and adds it to `site/appcast/windows.xml`. If the Windows installer isn't uploaded yet, it adds the Mac only; run it again once it is. Commit and push to the release PR.
7. **Merge the PR with a merge commit** (not squash or rebase), so the tagged commit stays in `main`'s history. The site deploys, and every Focal from the first version with the updater finds the release within a day; the menu-bar or tray icon gets a dot, and the person clicks to install. (`/api/release` is cached for an hour, so the home page's version and size can lag a little.)

Which number to raise is set out on that page, under "How releases work": patch for fixes, minor for new features, major only for breaking changes.

The disk image's window (its background, the icon layout and the arrow) comes from `assets/dmg/`. `dmg-settings.py` places the icons, and `background.html` is the design, rendered to `background.png` and `background@2x.png` by `assets/dmg/render.sh`. Run that again after changing the design. The script installs [dmgbuild](https://github.com/dmgbuild/dmgbuild) into `build/dmgbuild-venv` the first time; it writes the layout without opening Finder.

`./scripts/release.sh --dry-run` runs the same build and packaging without the certificate or notarization, to check the steps. Its disk image is not for sharing.

If Apple rejects a submission, the script prints Apple's log, which names each problem.

## When the certificate expires

Check when the certificate runs out with `security find-certificate -c "Developer ID Application" -p | openssl x509 -noout -enddate`. Downloads signed before then keep working, because each signature carries Apple's timestamp. For new releases after it, the Account Holder makes a new certificate and you import it the same way.

If `security find-identity -v -p codesigning` lists the certificate as not valid ("0 valid identities"), the Mac is missing Apple's intermediate certificate, which Xcode would normally install. Download "Developer ID - G2" from https://www.apple.com/certificateauthority/ and add it with `security add-certificates -k ~/Library/Keychains/login.keychain-db DeveloperIDG2CA.cer`.

## Windows

`scripts/release-windows.ps1` makes `dist/Focal-Setup.exe`, the Windows download. It's a per-user installer: it needs no administrator rights and installs Focal in `%LOCALAPPDATA%\Programs\Focal`. It adds a Start menu shortcut, puts the `focal` command on the user's PATH, and registers `focal://` links. The uninstaller in Settings › Apps › Installed apps removes all of that and turns Launch at login off. It keeps the settings (`%APPDATA%\Focal`) and the log (`%LOCALAPPDATA%\Focal`). The installer is defined in `packaging/windows/focal.iss`.

The `focal` command is `focal-cli.exe`, installed as `focal.com`. Windows runs `.com` before `.exe`, so `focal status` in a terminal reaches the console program and prints its answer, while `focal.exe` (the app) stays a windowed program.

The beta isn't code-signed (ADR-025), so Windows SmartScreen warns the first time someone runs the installer ("More info" › "Run anyway").

1. One-time: install [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`) and the Rust toolchain.
2. On Windows, with the version already set in `Cargo.toml`, run `powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1`. It downloads WinSparkle (the updater, ADR-036) at its pinned version the first time and checks its SHA-256, builds the release programs, then the installer, and writes the SHA-256 next to it. The update signature is added on the Mac, by `add-to-appcast.py`, after the release is published.
3. Try it as a downloader would. Run `dist\Focal-Setup.exe`, start Focal from the Start menu, open a new terminal and run `focal status`. Then uninstall it from Installed apps and check that the Start menu entry, the `focal` command and `focal://` links are gone.
4. Add it to the release with the Mac download: `gh release upload v1.2.3 dist/Focal-Setup.exe dist/Focal-Setup.exe.sha256`. The newest one is then always at https://github.com/ellaboevans/focal/releases/latest/download/Focal-Setup.exe.

The icon is `assets/focal.ico`, made from the 1024 px image in `assets/AppIcon.icns`. `build.rs` puts it and the version into `focal.exe` and `focal-cli.exe`.
