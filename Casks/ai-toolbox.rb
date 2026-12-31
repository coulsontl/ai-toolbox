cask "ai-toolbox" do
  version "1.2.9"

  on_arm do
    sha256 "cc296cdc10545afbbfe2adb648d21ed54507011e4e3efd07473ef2955bb70c60"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.9_aarch64.dmg"
  end

  on_intel do
    sha256 "a9466daebf688e892413128fc887e29d97007228ba05aabcad1a69442aca4295"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.9_x64.dmg"
  end

  name "AI Toolbox"
  desc "Desktop toolbox for managing AI coding assistant configurations"
  homepage "https://github.com/coulsontl/ai-toolbox"

  app "AI Toolbox.app"
end
