# Reporting a security issue

Do not open a public issue with details of a security flaw or a case that exposes someone’s files. Use [Report a vulnerability](https://github.com/nechel12/chipclean/security/advisories/new) if GitHub offers it on the **Security** tab. If the private form is unavailable, contact the maintainer through a private channel you already share. If you have none, ask for a private contact in an issue without describing the flaw.

Include the release tag or commit, Windows version, expected behavior, observed result and a minimal example using invented data. Remove usernames and paths from screenshots. Do not send credentials, registry dumps, personal files or logs from another person’s computer.

Relevant reports include unwanted file or registry changes, unexpected network transfers, incorrect handling of external cleanup rules, and problems with the integrity of releases. A rule file is data, but its contents can still influence what the application selects for cleanup.

Give the maintainer time to review the private report before publishing details. Fix status and affected releases should be confirmed in the advisory or [changelog](CHANGELOG.md); a report or fix on a development branch is not itself a published fix.
