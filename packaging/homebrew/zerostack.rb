class Zerostack < Formula
  desc "Minimalistic coding agent written in Rust, optimized for memory footprint and performance"
  homepage "https://github.com/gi-dellav/zerostack"
  version "1.8.7"
  license "GPL-3.0-only"

  on_macos do
    if Hardware::CPU.intel?
      url "https://github.com/gi-dellav/zerostack/releases/download/v1.8.7/zerostack-x86_64-apple-darwin.tar.gz"
      sha256 "716d6ebc406dc2e0599e05acf9a2dced6367940eaec05b1b1b7612af2bb962ff"
    else
      url "https://github.com/gi-dellav/zerostack/releases/download/v1.8.7/zerostack-aarch64-apple-darwin.tar.gz"
      sha256 "3e4a88573d5a2202ff0a01555e9088c0fa6efe349b6c72c4b1378c0d16426551"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/gi-dellav/zerostack/releases/download/v1.8.7/zerostack-x86_64-unknown-linux-musl.tar.gz"
      sha256 "245b0d8bcaacf137439d452b6daab41bc16c5e794044966fcc0935e95464cfe1"
    else
      url "https://github.com/gi-dellav/zerostack/releases/download/v1.8.7/zerostack-aarch64-unknown-linux-musl.tar.gz"
      sha256 "4a8b9b9c882f7f05f7f843ef8c747844a1516cbef323921a6ac3161133fde467"
    end
  end

  def install
    # darwin tarballs contain "zerostack", musl tarballs contain "zerostack-<target>"
    bin.install Dir["zerostack*"].first => "zerostack"
  end

  test do
    assert_match(/^zerostack /, shell_output("#{bin}/zerostack --version"))
  end
end
