module windows

// One already matching body assignment, with one row per recursive occurrence.
// A physical row may be bound at multiple positions in a self-join.
open util/ordering[Occurrence]
sig Occurrence { row: one Row }
sig Row {}
one sig Marks { old, delta: set Row }
fact Separate { no Marks.old & Marks.delta }

// Rows written during this round are outside the high-water mark.
fun eligible: set Occurrence { row.(Marks.old + Marks.delta) }
fun changed: set Occurrence { row.(Marks.delta) }
fun drivers: set Occurrence {
  { i: changed | i.prevs in row.(Marks.old) and i.nexts in eligible }
}

assert Partition {
  (Occurrence in eligible and some changed) implies one drivers else no drivers
}
check Partition for 4 expect 0

// Negative control. Allowing a delta on either side duplicates a derivation.
assert Unrestricted {
  Occurrence in eligible implies lone changed
}
check Unrestricted for 4 expect 1
