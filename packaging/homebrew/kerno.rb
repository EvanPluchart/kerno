cask "kerno" do
  version "2026.11.7"
  sha256 "7587844620a226797d71676b0d797bc55b429c75ce1948fb9fa80d40fea3ed6e"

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
