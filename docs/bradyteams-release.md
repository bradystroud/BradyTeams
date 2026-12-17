# BradyTeams releases and updates

Every push to `main` that changes the app becomes a macOS release.
`.github/workflows/bradyteams-release.yml` runs only in `bradystroud/BradyTeams`.

## What a release does

1. It picks the next version. Major.minor comes from `packaging/macos/VERSION`. The patch number is one higher than the newest `v<major>.<minor>.*` tag.
2. It runs `scripts/build-macos.sh` with the Developer ID identity. The script builds the arm64 `.app`, signs it with the hardened runtime, notarizes it, and staples the ticket.
3. It creates the GitHub release `v<version>` with two copies of the zip:
   - `bradyteams-<version>-macos-arm64.zip`: the updater downloads this name.
   - `BradyTeams-macos.zip`: a stable name for `releases/latest/download/BradyTeams-macos.zip`.
4. It writes `Casks/bradyteams.rb` in [bradystroud/homebrew-tap](https://github.com/bradystroud/homebrew-tap) for the new version. The first release creates the cask.

Pushes that change only docs, Markdown, `site/` or agent config do not release.
To release without a push, run the workflow from the Actions tab.

To start a new minor line, change `packaging/macos/VERSION` (for example to `1.1`). The next release is `1.1.0`.

The versions start at `1.0` so that they never mix with the upstream `v0.x` tags.

## How the app updates

A release build knows its tag (`TEAMS_RELEASE_TAG`). Every 6 hours, and from Settings > General > Check now, it reads the newest releases of this repo.

On macOS the app replaces itself only when all of these are true:

- It runs from a `.app` bundle with a Developer ID signature (a team ID).
- It can write in the folder that holds the bundle, for example `/Applications`.
- `RUSTY_TEAMS_DISABLE_UPDATES` is not set.

Otherwise it opens the release page.

The update steps (`crates/app-base/src/mac_update.rs`):

1. The user clicks "Update now". The app downloads the zip and compares it with the SHA-256 digest that GitHub publishes.
2. The app unpacks the zip into `~/Library/Caches/<bundle id>/update/app`.
3. `codesign --verify --strict --deep` must accept the new bundle with the running bundle's identifier and team. Its `CFBundleShortVersionString` must be the release version.
4. The user clicks "Restart now". A small shell script waits for the app to quit, moves the old bundle aside, moves the new one in, and opens it. If the move fails, the script puts the old bundle back. The script writes `swap.log` in the update folder.

The bundle identifier and the team stay the same, so camera, microphone and screen permissions stay granted.

## Secrets

Set these once with `gh secret set <NAME> -R bradystroud/BradyTeams`. They are the same values as in `bradystroud/browser`. Without them the workflow skips the release and shows a warning.

| Secret | What it is |
| --- | --- |
| `DEVELOPER_ID_P12_BASE64` | The "Developer ID Application: BRADY MATTHEW STROUD" certificate and key, exported as `.p12`, base64 |
| `DEVELOPER_ID_P12_PASSWORD` | The password of that export |
| `NOTARY_API_KEY_BASE64` | The App Store Connect API key (`.p8`) for `notarytool`, base64 |
| `NOTARY_API_KEY_ID` | That key's ID |
| `NOTARY_API_ISSUER` | The issuer ID |
| `HOMEBREW_TAP_TOKEN` | Optional. A fine-grained token with Contents: read and write on `bradystroud/homebrew-tap` only. Without it the cask is not updated |

Delete the exported `.p12` and `.p8` files after you store them.

## The first install

A local build is ad-hoc signed and has no team, so it does not update itself. Install the first signed release by hand:

```
brew install --cask bradystroud/tap/bradyteams
```

Or download `BradyTeams-macos.zip`, unzip it, and move `BradyTeams.app` into `/Applications`. The releases after it install themselves. The cask has `auto_updates true`, so `brew upgrade` does not replace an app that updated itself.

## When a release fails

The workflow stops at the first failed step and publishes nothing after it. If it fails after the GitHub release exists, delete that release and its tag, then run the workflow again:

```
gh release delete v<version> --cleanup-tag -R bradystroud/BradyTeams
```
