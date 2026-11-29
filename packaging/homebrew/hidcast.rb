# Homebrew cask template. Publish as Casks/hidcast.rb in ignito-dev/homebrew-tap,
# Casks/hidcast.rb, filling in version and sha256 from the release .dmg:
#   shasum -a 256 dist/HIDCast.dmg
cask "hidcast" do
  version "0.1.0"
  sha256 "REPLACE_WITH_SHA256_OF_DMG"

  url "https://github.com/ignito-dev/hidcast/releases/download/v#{version}/HIDCast.dmg"
  name "HIDCast"
  desc "Use your keyboard and mouse on another computer through a USB dongle"
  homepage "https://github.com/ignito-dev/hidcast"

  depends_on macos: ">= :monterey"

  app "HIDCast.app"
  binary "#{appdir}/HIDCast.app/Contents/MacOS/hidcast"

  zap trash: "~/Library/Application Support/hidcast"
end
