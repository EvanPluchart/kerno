# Homebrew cask

`kerno.rb` is a Homebrew cask for the Apple-silicon `.dmg` of each release. It is published from a personal
tap, because the official `homebrew/cask` repository does not take Kerno yet: it accepts only notarized apps
and asks for a project that is already noticeable (stars, forks, users). Kerno's builds are signed ad hoc, not
notarized. Once a release is notarized and the project has an audience, the same cask can be proposed there.

## Publish it once

1. Create the public repository `EvanPluchart/homebrew-tap` on GitHub. The `homebrew-` prefix is what lets
   `brew` find it as the tap `evanpluchart/tap`.
2. Put `kerno.rb` at `Casks/kerno.rb` in it, commit and push.
3. Check it on a Mac with Homebrew:

   ```sh
   brew tap evanpluchart/tap
   brew audit --cask --online evanpluchart/tap/kerno
   brew style evanpluchart/tap/kerno
   brew install --cask evanpluchart/tap/kerno
   ```

Users then install Kerno with one command:

```sh
brew install --cask evanpluchart/tap/kerno
```

`brew upgrade` follows new releases once the cask is bumped. The cask says `auto_updates true` because Kerno
replaces its own `Kerno.app`, so `brew upgrade` leaves an installed copy alone unless it is run with `--greedy`.
`brew uninstall --zap --cask kerno` also removes `~/Library/Application Support/Kerno` (connections, settings,
history and Kerno's password file).

## Bump it at each release

In the tap's clone, with the new version in `v`:

```sh
v=2026.11.7; sha=$(curl -fsSL "https://github.com/EvanPluchart/kerno/releases/download/v$v/SHA256SUMS" | awk -v f="Kerno-$v-macos-arm64.dmg" '$2 == f {print $1}')
sed -i '' -e "s/^  version \".*\"/  version \"$v\"/" -e "s/^  sha256 \".*\"/  sha256 \"$sha\"/" Casks/kerno.rb
```

Check that `sha` is not empty (`grep sha256 Casks/kerno.rb`), run the `brew audit` line above, then commit and
push. Keep `packaging/homebrew/kerno.rb` in this repository in step, so the next bump starts from the same file.
