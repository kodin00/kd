<!-- Classification: PUBLIC -->
# Security

## Report a vulnerability

Use [GitHub's private vulnerability reporting](https://github.com/kodin00/kd/security/advisories/new). Please do not open a public issue.

Say what an attacker can do, how to reproduce it, and the output of `kd --version`. Leave out real tokens and personal data.

Fixes go into the newest release. Older releases are not patched.

## What counts

kd runs other companies' coding agents on your machine, so these matter most:

- **Access control**: a repository, skill or MCP server that runs something, before you said so. The agent you talk to is different: it has full access to your machine by design, see the README.
- **Secrets management**: a credential that ends up in arguments, logs, session files or another provider's hands.
- **Input validation**: model or tool output that controls your terminal or what kd itself writes outside the project directory.
- **Supply chain**: a way past the installer's checksum, or a dependency or workflow that is not what it says.

What a model decides to do is up to its vendor and to you: kd does not ask before it acts.

## Check a download

`install.sh` compares the SHA-256 by itself. To also check that a tarball was built by this repository's workflow:

```sh
gh attestation verify kd-<target>.tar.gz --repo kodin00/kd
```
