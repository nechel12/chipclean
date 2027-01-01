# Privacy cleanup boundaries

The Explorer registry history categories (RunMRU, TypedPaths, RecentDocs
and WordWheelQuery) currently provide a read-only count. This also applies
to a mixed file/registry rule: it cannot partially remove the file half.
The scanner enumerates names, not value data. An inaccessible or changed
key or exceeded traversal limit is reported as an incomplete scan.
Protected trees, registry links and whole-key removal rules are not followed.

Removing registry trees would discard key security descriptors; a .reg
file cannot restore them. A future value-only cleanup needs a frozen list,
explicit registry view, exact typed backup of every approved value, and
validation of the same key and value before removal. No registry cleanup
is available here until those conditions are met.
