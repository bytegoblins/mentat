module history

// Every pet exists at t1. Delete some at t2, then project away the pet id.
sig Person {}
sig Pet { owner: one Person }
one sig Edit { gone: set Pet }
abstract sig Branch {}
one sig Live, Past extends Branch {}

fun hits: Branch -> Person {
  (Live -> ((Pet - Edit.gone).owner)) + (Past -> (Edit.gone.owner))
}

// UNION deduplicates across branches. Compare the full projected row per owner.
assert Snapshot {
  Branch.hits = Pet.owner
}
check Snapshot for 4 expect 0

// Keeping branch identity models UNION ALL after branch-local DISTINCT.
assert Disjoint {
  all p: Person | lone hits.p
}
check Disjoint for 4 expect 1
