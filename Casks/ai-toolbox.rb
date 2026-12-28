cask "ai-toolbox" do
  version "1.2.8"

  on_arm do
    sha256 "500d7ae763a522717c92edd8507ed97b94c258b1a1361d156de0c8b6ae51f6e4"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.8_aarch64.dmg"
  end

  on_intel do
    sha256 "06adc3a5b3dac3bc51d9788c24ab249a6dd12791917890e2c5bc06db7b34044f"
    url "https://github.com/coulsontl/ai-toolbox/releases/download/v#{version}/AI.Toolbox_1.2.8_x64.dmg"
  end

  name "AI Toolbox"
  desc "Desktop toolbox for managing AI coding assistant configurations"
  homepage "https://github.com/coulsontl/ai-toolbox"

  app "AI Toolbox.app"
end
