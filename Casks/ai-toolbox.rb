cask "ai-toolbox" do
  version "1.2.7"

  on_arm do
    sha256 "aaf629b875fe64037c820ee20b112ecbe334201954eb78f22ce458fdf3051fdc"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.7_aarch64.dmg"
  end

  on_intel do
    sha256 "7055afa88f427242ce4097a0a996f7d79d628b57796a44cc1469ea47cc4ad73f"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.7_x64.dmg"
  end

  name "AI Toolbox"
  desc "Desktop toolbox for managing AI coding assistant configurations"
  homepage "https://github.com/coulsontl/ai-toolbox"

  app "AI Toolbox.app"
end
