# Firefox browsing history

The Firefox history row shows a read-only estimate for a closed profile, not a cleanup action. When SQLite working files are present, ChipClean skips the database instead of reporting a stale count as current. It does not open Places for writing, checkpoint its journal or erase visit records in a live profile. To clear history, use Firefox's own Clear Recent History dialog (`Ctrl`+`Shift`+`Delete`) and review the selected data categories.

The fixture suite models an eventual standalone-database backend. Removing visits also clears `visit_count` and `last_visit_date` on retained places. A bookmark is preserved even if its cached reference count is stale. An unsupported schema or a failing update rolls back the transaction. This is not a claim that the fixture transaction can safely be run on a live Firefox profile; safely binding a scanned database and its sidecars to an approved operation is separate work.
