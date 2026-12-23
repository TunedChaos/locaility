# packaging/homebrew/locaility.rb
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Homebrew formula for LocAIlity (standalone Rust multi-call binary).
# Release automation publishes the tarballs and SHA256SUMS on GitHub Releases;
# update `version` and each `sha256` from SHA256SUMS when publishing to a tap.

class Locaility < Formula
  desc "Local-first AI gateway, scheduler, and agent workflow toolkit"
  homepage "https://github.com/flyingmongoose/locaility"
  version "0.7.2"
  license "AGPL-3.0-or-later"

  on_macos do
    on_arm do
      url "https://github.com/flyingmongoose/locaility/releases/download/v#{version}/locaility-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/flyingmongoose/locaility/releases/download/v#{version}/locaility-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
    on_intel do
      url "https://github.com/flyingmongoose/locaility/releases/download/v#{version}/locaility-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_SHA256_FROM_RELEASE_SHA256SUMS"
    end
  end

  def install
    bin.install "locaility-gateway"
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
