cask "ai-toolbox" do
  version "1.2.6"

  on_arm do
    sha256 "06192919a3c0138425616f074c89551149e7c0b61bdc9e877fabae43968acfbe"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.6_aarch64.dmg"
  end

  on_intel do
    sha256 "5d050334f9f33d5f59bc7e8d7a06a54fa1b8f54611fce50c9a574c5c8f6e5c90"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.6_x64.dmg"
  end

  name "AI Toolbox"
  desc "Desktop toolbox for managing AI coding assistant configurations"
  homepage "https://github.com/coulsontl/ai-toolbox"

  app "AI Toolbox.app"
end
