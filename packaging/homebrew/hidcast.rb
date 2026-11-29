# Homebrew cask template. Publish as Casks/hidcast.rb in ignito-dev/homebrew-tap.
# Fill in version and the sha256 of each release .dmg (from SHA256SUMS.txt on
# the release page). The release workflow's "tap" job does this and opens a
# pull request against the tap when run by hand with a TAP_TOKEN secret.
cask "hidcast" do
  version "0.1.0"

  on_arm do
    sha256 "REPLACE_WITH_SHA256_OF_ARM64_DMG"

    url "https://github.com/ignito-dev/hidcast/releases/download/v#{version}/HIDCast-#{version}-macos-arm64.dmg"
  end
  on_intel do
    sha256 "REPLACE_WITH_SHA256_OF_X86_64_DMG"

    url "https://github.com/ignito-dev/hidcast/releases/download/v#{version}/HIDCast-#{version}-macos-x86_64.dmg"
  end

  name "HIDCast"
  desc "Use your keyboard and mouse on another computer through a USB dongle"
  homepage "https://github.com/ignito-dev/hidcast"

  depends_on macos: ">= :monterey"

  app "HIDCast.app"
  binary "#{appdir}/HIDCast.app/Contents/MacOS/hidcast"

  zap trash: "~/Library/Application Support/hidcast"
end
