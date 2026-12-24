module catalog

// Two generations, one writer commit. Query after open refreshes on mismatch.
abstract sig Gen {}
one sig Old, New extends Gen {}
abstract sig Phase {}
one sig Start, ReadSource, Ready extends Phase {}
one sig Reader {
  var phase: one Phase,
  var current, source, version: one Gen
}
fact Init {
  Reader.phase = Start
  Reader.current = Old
  Reader.source = Old
  Reader.version = Old
}

abstract sig Mode {}
one sig Atomic, Split extends Mode {}

pred step[mode: Mode] {
  // The writer can commit before, during or after opening.
  (Reader.current = Old and Reader.current' = New and
    Reader.phase' = Reader.phase and Reader.source' = Reader.source and
    Reader.version' = Reader.version)
  or
  (Reader.phase = Start and Reader.phase' = ReadSource and
    Reader.source' = Reader.current and Reader.current' = Reader.current and
    Reader.version' = Reader.version)
  or
  (Reader.phase = ReadSource and Reader.phase' = Ready and
    Reader.version' = (mode = Atomic => Reader.source else Reader.current) and
    Reader.source' = Reader.source and Reader.current' = Reader.current)
  or
  (Reader.phase = Ready and Reader.phase' = Ready and
    Reader.current' = Reader.current and Reader.version' = Reader.version and
    Reader.source' = Reader.source)
}

pred coherent {
  (Reader.phase = Ready and Reader.version = Reader.current)
    implies Reader.source = Reader.current
}
assert Snapshot { (always step[Atomic]) implies always coherent }
check Snapshot for 5 steps expect 0
assert SplitReads { (always step[Split]) implies always coherent }
check SplitReads for 5 steps expect 1
run Interleaving {
  always step[Atomic]
  eventually (Reader.phase = ReadSource and Reader.current = New and Reader.source = Old)
  eventually Reader.phase = Ready
} for 5 steps expect 1
