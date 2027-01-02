# Registry cleanup and .reg imports

Automatic cleanup has one writable hive per scan. In a verified, non-elevated medium-integrity session it is HKCU. In an elevated administrator session it is HKLM, and only if the administrator is the same user as the ordinary interactive shell. Under other credentials, an absent shell or an unverified token, the scan does not authorize writes. Whole-key findings remain diagnostic in either mode.

The confirmation lists the values selected from that scan. Changing the selection, actor or physical 32/64-bit view invalidates consent. The worker checks the actor again before removing a value. If that check fails partway through, it stops rather than continuing when the desktop comes back. A targeted undo uses the in-memory receipt from that cleanup. It restores only values recorded as deleted, in the same hive and view, and will not overwrite a different value that has since appeared.

An explicit Editor import is separate. A verified user can import to HKCU and their own SID below HKU; HKLM needs verified same-user elevation. HKCR, HKCC and other users' hives are read-only. Files recognized as cleanup candidates cannot be used for ordinary import or general rollback. A generic backup restore requires existing keys; it cannot recreate their original permissions. These rules also apply when restoring .reg data from a snapshot. They do not describe the separate raw value editor or its search-and-replace commands.

For a runtime check, use a disposable Windows VM with an interactive shell. Unit tests with synthetic identities check the policy, not UAC behavior on a desktop.
