# packaging/homebrew/locaility.rb
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Reference Homebrew formula template for LocAIlity (standalone Rust multi-call
# binary). Every GitHub Release runs scripts/render-homebrew-formula.sh against
# dist/SHA256SUMS and attaches a ready-to-install `locaility.rb` asset with real
# version and SHA-256 digests:
#   curl -fsSLO https://github.com/TunedChaos/locaility/releases/latest/download/locaility.rb
#   brew install --formula ./locaility.rb

class Locaility < Formula
  desc "Local-first AI gateway, scheduler, and agent workflow toolkit"
  homepage "https://github.com/TunedChaos/locaility"
  version "0.9.2"
  license "AGPL-3.0-or-later"

  on_macos do
    on_arm do
      url "https://github.com/TunedChaos/locaility/releases/download/v#{version}/locaility-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/TunedChaos/locaility/releases/download/v#{version}/locaility-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
    on_intel do
      url "https://github.com/TunedChaos/locaility/releases/download/v#{version}/locaility-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
  end

  def install
    bin.install "locaility-gateway"
    %w[LICENSE LICENSE-APACHE NOTICE ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md].each do |doc|
      prefix.install doc if File.exist?(doc)
    end
    %w[
      locaility
      locaility-node
      llm-use
      llm-ask
      llm-find
      locaility-mcp
    ].each do |name|
      bin.install_symlink "locaility-gateway" => name
    end
  end

  test do
    assert_match "locaility", shell_output("#{bin}/locaility-gateway --version")
    assert_match "locaility", shell_output("#{bin}/locaility --version")
  end
end
