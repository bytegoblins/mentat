module scopes

// Observable state at the transaction boundary. A caller can abort voluntarily.
// Null links are represented by a present row without a target.
sig Person {}
one sig DB {
  rows: set Person,
  ref: Person -> lone Person,
  friend: Person -> Person,
  a,b: one Person
}
fact OnlyPresent { Person.(~(DB.ref)) in DB.rows }
fun closure[r: Person -> Person]: Person -> Person { (Person -> Person) & *(r + ~r) }
fun baseline: Person -> Person { closure[DB.ref] }
fun hypothesis: Person -> Person { DB.a -> DB.b }
fun tentative: Person -> Person { closure[DB.ref + hypothesis] }
pred validStart { no baseline & DB.friend }
pred violation { some tentative & DB.friend }
abstract sig Action {}
one sig Commit, Abort extends Action {}
abstract sig Outcome {}
one sig Refused, Published, Cancelled extends Outcome {}
one sig Call { action: one Action }
fun decision: Outcome {
  (Call.action = Abort => Cancelled else
    ((some (DB.a.baseline -> DB.b.baseline + DB.b.baseline -> DB.a.baseline) & DB.friend)
      => Refused else Published))
}
fun visible: Person -> Person { decision = Published => tentative else baseline }
pred nullPair { some disj x,y: DB.rows | no (x+y).(DB.ref) and x->y not in baseline }
run TwoNulls { nullPair and some Person - DB.rows } for 4 expect 1
run Voluntary { validStart and Call.action = Abort and some tentative - baseline } for 4 expect 1
run TryMerge { validStart and Call.action = Commit and DB.a != DB.b } for 4 expect 1
run Legal { validStart and Call.action = Commit and some DB.friend and not violation and some tentative - baseline } for 4 expect 1
run Conflict { validStart and Call.action = Commit and violation and DB.a->DB.b not in DB.friend and DB.b->DB.a not in DB.friend } for 4 expect 1
assert OutcomeExact {
  validStart implies {
    (decision = Published iff (Call.action = Commit and not violation))
    (decision = Refused iff (Call.action = Commit and violation))
    (decision = Cancelled iff Call.action = Abort)
  }
}
check OutcomeExact for 4 expect 0
assert Restored {
  (validStart and (Call.action = Abort or violation)) implies visible = baseline
}
check Restored for 4 expect 0
assert RefuseAll {
  (validStart and Call.action = Commit and some DB.friend and some tentative - baseline)
    implies violation
}
check RefuseAll for 4 expect 1
assert LeakAfterAbort {
  (validStart and Call.action = Abort) implies tentative = baseline
}
check LeakAfterAbort for 4 expect 1
assert SharedNullIdentity {
  let missing = DB.rows - (DB.ref).Person |
    closure[DB.ref + (missing -> missing)] = baseline
}
check SharedNullIdentity for 4 expect 1
