# Workbench source and release rules

This repository contains the distributable Windows application. Keep private project history, task evidence, test channel configuration, build logs, credentials and business data out of commits and release assets. Preserve the licenses of third-party dependencies.

Use the existing Workbench version and Chinese release note logic in packaging/release_flow.py. Continue authorized changes through the trusted intake, acceptance and builder flow. Final release authorization and signing belong to the trusted runner outside this source tree. Use one GitHub Release channel; never upload a private acceptance record or release signing key. See docs/operations/windows-build.md for build, signature, release asset and HTTPS readback requirements.
