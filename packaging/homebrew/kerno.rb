cask "kerno" do
  version "2026.12.1"
  sha256 "1d0601dd6febb89e3449bbd4f37a8af6609f43a4b064bfdc8c27f3a08fc0f77b"

  url "https://github.com/EvanPluchart/kerno/releases/download/v#{version}/Kerno-#{version}-macos-arm64.dmg"
  name "Kerno"
  desc "Native SQL client for PostgreSQL, MySQL, MariaDB and SQLite"
  homepage "https://evanpluchart.github.io/kerno/"

  livecheck do
    url :url
    strategy :github_latest
  end

  # Kerno replaces its own Kerno.app when a release is out (docs/GUIDE.md, "Updates").
  auto_updates true
  depends_on arch: :arm64

  app "Kerno.app"

  # Kerno's data folder (docs/GUIDE.md, "Where Kerno keeps its data"). Passwords kept in the
  # macOS Keychain instead are not removed.
  zap trash: "~/Library/Application Support/Kerno"

  caveats <<~EOS
    Kerno is not notarized by Apple. The first time, macOS says it cannot check the app:
    open System Settings > Privacy & Security and click Open Anyway, or run

      xattr -dr com.apple.quarantine #{appdir}/Kerno.app
  EOS
end
