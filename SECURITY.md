<!-- Classification: PUBLIC -->
# Security

## Report a vulnerability

Use [GitHub's private vulnerability reporting](https://github.com/kodin00/kd/security/advisories/new). Please do not open a public issue.

Say what an attacker can do, how to reproduce it, and the output of `kd --version`. Leave out real tokens and personal data.

Fixes go into the newest release. Older releases are not patched.

## What counts

kd runs other companies' coding agents on your machine, so these matter most:

- **Access control**: a repository, skill or MCP server that runs something, or raises its own permissions, without you agreeing.
- **Secrets management**: a credential that ends up in arguments, logs, session files or another provider's hands.
- **Input validation**: model or tool output that controls your terminal or escapes the project directory.
- **Supply chain**: a way past the installer's checksum, or a dependency or workflow that is not what it says.

What a model decides to write is up to its vendor. What kd lets it do is up to us.

## Check a download

`install.sh` compares the SHA-256 by itself. To also check that a tarball was built by this repository's workflow:

```sh
gh attestation verify kd-<target>.tar.gz --repo kodin00/kd
```
