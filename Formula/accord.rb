class Accord < Formula
  desc "Coordinate coding agents across Git repositories"
  homepage "https://github.com/it-is-i-lobster-tail/accord-cli"
  url "https://github.com/it-is-i-lobster-tail/accord-cli/releases/download/v0.1.0-beta.6/accord-macos-arm64.tar.gz"
  version "0.1.0-beta.6"
  sha256 "e07e7a1ae4395a327e27d1ea1c90a7944534b41d19e51b6da9fbb70a6b9d3130"
  license "MIT"

  depends_on arch: :arm64
  depends_on :macos

  def install
    libexec.install "accord", "accordd"
    bin.install_symlink libexec/"accord", libexec/"accordd"
  end

  test do
    ENV["HOME"] = testpath.to_s
    ENV["ACCORD_HOME"] = (testpath/"accord-home").to_s
    ENV.prepend_path "PATH", bin
    %w[accord accordd].each do |name|
      assert_equal (libexec/name).realpath, (bin/name).realpath
      assert_equal "#{name} #{version.to_s.split("-").first}", shell_output("#{name} --version").strip
    end
    system bin/"accord", "config", "validate"
  end
end
