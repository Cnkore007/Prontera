# Security Policy

## Supported versions

| Version | Supported |
| --- | --- |
| Latest release | ✅ |
| Older releases | ⚠️ Best effort |

## Reporting a vulnerability

Please **do not open a public issue** for a security vulnerability.

Use [GitHub Private Vulnerability Reporting](https://github.com/Cnkore007/Prontera/security/advisories/new) to report it privately.

Include:

- Affected version or commit
- Reproduction steps
- Expected and actual behavior
- Impact and any relevant logs with secrets removed

We aim to acknowledge reports within 7 days.

## Scope

This repository contains server source code, tests, and localization scaffolding only. It does not contain official client assets, exported client data, private keys, runtime databases, or production credentials.

## Agent rules

- Agents must not request, print, copy, or store production secrets.
- Agents must not open public issues for suspected vulnerabilities.
- Agents may prepare a fix on a branch, but must not publish it or create a release without maintainer approval.
