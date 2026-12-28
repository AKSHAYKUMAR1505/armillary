# Contributing to Armillary

Thanks for your interest. Armillary is a Mac app that gathers the session history of your AI coding agents into one private archive. See [README.md](README.md) for what it does, the privacy model and detailed build instructions.

## What you need

macOS (the only supported platform), Rust 1.95 or newer (from [rustup.rs](https://rustup.rs)), Node.js 22.12 or newer with npm, and the Xcode command line tools.

## Build

```sh
npm install
tools/build-release.sh
```

See [README.md](README.md) for what the build script does and for the development workflow.

## Test

```sh
tools/test-all.sh
```

This runs every suite: the Rust workspace, the Tauri app crate, and vitest in `app`, `design` and each package in `ui/`. The web suites alone (`tools/test-all.sh test-logs web`) run on Linux too and take about 1 minute there (after `npm ci`, about 3 seconds). The full run including the Rust and app suites needs macOS.

## Picking an issue

Look for the [good first issue](https://github.com/draarivpatel-ui/armillary/labels/good%20first%20issue) or [help wanted](https://github.com/draarivpatel-ui/armillary/labels/help%20wanted) label. Ask in the issue that you take it, and it is then kept for you.

## Changes and tests

Every change needs a test that fails without it. Add the test in the same pull request as the change. Run the whole suite before opening a pull request.

## AI help

AI tools are fine when said openly in the pull request.

## License

By contributing you agree that your contribution is licensed under the MIT License in [LICENSE](LICENSE).
