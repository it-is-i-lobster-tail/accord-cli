class Accord < Formula
  desc "Coordinate coding agents across Git repositories"
  homepage "https://github.com/it-is-i-lobster-tail/accord-cli"
  url "https://github.com/it-is-i-lobster-tail/accord-cli/releases/download/v0.1.0-beta.5/accord-macos-arm64.tar.gz"
  version "0.1.0-beta.5"
  sha256 "a33d81a94ac2e845e3b69ad75fdfb913b803989bf8fe8b7bb2a33094ea22f1af"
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
