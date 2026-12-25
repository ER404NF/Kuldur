# Prints the packaging step of release.yml for Apple Silicon, so that the Mac
# check packages the app exactly as a release does.
require "yaml"

steps = YAML.load_file(".github/workflows/release.yml", aliases: true)["jobs"]["macos"]["steps"]
text = steps.find { |step| step["name"] == "Build app and package" }["run"]
text = text.gsub("${{ matrix.target }}", "aarch64-apple-darwin").gsub("${{ matrix.arch }}", "arm64")
text = text.gsub(/\$\{\{ matrix\.target == .*? \}\}/, "aarch64")
abort "unknown expression in release.yml" if text.include?("${{")
puts text
