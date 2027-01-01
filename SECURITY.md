# Security Policy

## Supported versions

Security fixes are made on `main` and included in the next release. The latest
tagged release (currently the 1.11.x line) is the supported version.

## Reporting a vulnerability

Please report security issues privately through GitHub's
**Security → Report a vulnerability** form on
<https://github.com/sneak256/qemu-fs-rs/security/advisories/new>.
Do not open a public issue for an unfixed vulnerability.

Include, when possible:

- qemu-fs version, Python version, OS and architecture
- image format/filesystem and the operation being performed
- a minimal synthetic reproducer or a precise description of the malformed
  fields (do not send private disk images, credentials, or personal data)
- observed impact (panic, out-of-bounds read, unbounded allocation, path
  traversal, write corruption, etc.)

The maintainer will acknowledge the report and coordinate disclosure through
the GitHub advisory. Please allow time for a fix and release before publishing
details.

## In scope

- Panics, out-of-bounds reads, or excessive memory/CPU use caused by malformed
  image or filesystem metadata
- Path traversal or escaping the requested extraction directory in `extract()`
- Incorrect bounds checks or corruption in write/format paths
- CLI argument or archive-handling injection issues

General hardening suggestions and correctness bugs without a security impact
can be reported as normal GitHub issues.
