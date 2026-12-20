# Security policy

Bya Mail handles email accounts and local mail, so security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue** for a security problem. Use GitHub's private vulnerability reporting:

**https://github.com/ifoundhim/Bya_Email_Rust/security/advisories/new**

Include what you found, how to reproduce it, and the version or commit you tested. Do not include real passwords, OAuth tokens, private email addresses, or raw mailbox contents in the report; redact them or use synthetic data. If the problem needs a specific message to reproduce, describe how to generate one instead of sending a real message.

## What to report privately

Examples: credential handling, OAuth flows, TLS/STARTTLS validation, HTML/remote-image sanitization, path traversal in mailbox or attachment handling, unsafe file handling, or import of untrusted mail data.

General bugs and usage questions belong in [Issues](https://github.com/ifoundhim/Bya_Email_Rust/issues) or [Discussions](https://github.com/ifoundhim/Bya_Email_Rust/discussions).

## Supported versions

Security fixes target the `main` branch and the latest release, when releases are available.

## Disclosure

Please give a reasonable amount of time to investigate and ship a fix before publishing details. Credit can be included in the advisory or release notes if you would like.
