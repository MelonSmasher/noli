#!/usr/bin/env bash
# Platform-specific Rust tests for pushes and pull requests on Apple silicon
# macOS: the code that differs by operating system (processes, terminals,
# files, sockets, Mesh). Linux and Windows run the server's unit tests for
# every change; tag releases and the nightly run execute the full suite on
# every platform.
set -euo pipefail
cargo test --locked -p noli-platform -p noli-host -p noli-mesh
cargo test --locked -p noli-forge --lib clone::
cargo test --locked -p noli-server --test lifecycle --test terminal --test native_resources --test rpc --test delivery --test session_settings --test ssh_proxy
