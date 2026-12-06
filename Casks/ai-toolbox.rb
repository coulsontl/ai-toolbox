cask "ai-toolbox" do
  version "1.2.5"

  on_arm do
    sha256 "afe35f67e3fc9bc4ed1b1dcb10bd9bd684cb780b165067914b60f92f7267a9a1"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.5_aarch64.dmg"
  end

  on_intel do
    sha256 "06c4279d205bcc9dcb7afa1f08ad4ac841dcb8e854338ba9bc32e29211c92d91"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.5_x64.dmg"
  end

  name "AI Toolbox"
  desc "Desktop toolbox for managing AI coding assistant configurations"
  homepage "https://github.com/coulsontl/ai-toolbox"

  app "AI Toolbox.app"
end
