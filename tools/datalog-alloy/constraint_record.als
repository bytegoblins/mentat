module constraint_record

// What a transaction has to remember, so that the check at its end is right. One
// constraint, `:- t(X), bad(X).`, on one connection. The code: `News` and `check_denials` in
// crates/datalog/src/guard.rs, `note_old` in follow.rs, `add` in watch.rs, and transaction.rs.
//
// constraints.als says why it is enough to look at the rows that came.
//
// Left out: rows that went (nothing changes but the name), rules that change (they set
// All, as a new constraint does) and other connections, which check their own writes.

sig Row {}
sig Bad in Row {}

abstract sig Flag {}
one sig Active,       // the constraint exists, as this transaction sees it
        ActiveInFile, // ... and as others do
        Open,         // in a transaction
        Came,         // rows came
        Many,         // too many to note them, or somebody else's
        All           // check in full, whatever happened
  extends Flag {}
var sig on in Flag {}
var sig file, now, noted in Row {}
// For undoing to a savepoint. `Point` is there while one is open.
var lone sig Point in Open {}
var sig onBefore in Flag {}
var sig nowBefore in Row {}
// Somebody wrote SQL outside of a transaction of ours, which we have put off.
var lone sig Outside in Open {}

abstract sig Fault {}
one sig SharedNotes,   // use the notes for stored results, which a question uses up
        ManyIsNothing, // forget that rows came when there are too many to note
        UndoForgets,   // an undone savepoint takes the notes from before it along
        DeclareShort,  // look only at new rows even for a new constraint
        RawIgnored     // don't notice the caller's own SQL
  extends Fault {}
one sig Config { faults: set Fault }
pred with[f: Fault] { f in Config.faults }

pred samePoint { Point' = Point and onBefore' = onBefore and nowBefore' = nowBefore }
pred inside { Open in on and file' = file and Outside' = Outside }
pred ended { file' = now' and no noted' and no Point' and no onBefore' and no nowBefore'
  and Outside' = Outside }

pred begin { Open not in on and on' = on + Open
  file' = file and now' = now and noted' = noted and samePoint and Outside' = Outside }
pred add { inside and samePoint
  some r: Row - now | now' = now + r and noted' = (Many in on => noted else noted + r)
  on' = on + Came }
pred addMany { inside and samePoint and now in now' and now != now' and no noted'
  on' = (with[ManyIsNothing] => on - Came else on + Came + Many) }
pred remove { inside and samePoint and on' = on and noted' = noted
  some r: now | now' = now - r }
pred question { inside and samePoint and on' = on and now' = now
  noted' = (with[SharedNotes] => none else noted) }
pred raw { inside and samePoint and noted' = noted
  on' = (with[RawIgnored] => on else on + Came + Many) }
pred declare { inside and samePoint and Active not in on and now' = now and noted' = noted
  on' = on + Active + (with[DeclareShort] => none else All) }
pred savepoint { inside and no Point and on' = on and now' = now and noted' = noted
  some Point' and onBefore' = on and nowBefore' = now }
pred undo { inside and some Point and no Point' and now' = nowBefore
  // The notes stay as they are. Those too many only take time.
  on' = (with[UndoForgets] => onBefore - Came else onBefore + (on & (Came + Many)))
  noted' = (with[UndoForgets] => none else noted)
  no onBefore' and no nowBefore' }

// The check at the end.
pred broken {
  // `or` binds less than `=>`.
  (All in on or (Came in on and Many in on)) => some now & Bad
  else Came in on and some noted & now & Bad
}
pred commit { Open in on and (Active in on implies not broken) and now' = now and ended
  on' = on & Active + (Active in on => ActiveInFile else none) }
pred giveUp { Open in on and now' = file and ended
  on' = on & ActiveInFile + (ActiveInFile in on => Active else none) }
pred outside { Open not in on and now' = file' and on' = on and noted' = noted and samePoint
  some Outside' }
pred stay { on' = on and file' = file and now' = now and noted' = noted and samePoint
  Outside' = Outside }

fact Traces {
  no on and no noted and no Point and no onBefore and no nowBefore
  no Outside and now = file
  always (begin or add or addMany or remove or question or raw or declare or savepoint
    or undo or commit or giveUp or outside or stay)
}

pred holds { always ((ActiveInFile in on and no Outside) implies no file & Bad) }

assert Right { no Config.faults implies holds }
check Right for 3 but 9 steps expect 0

// Each mistake lets a violation in.
assert Shared { Config.faults = SharedNotes implies holds }
check Shared for 3 but 9 steps expect 1
assert Forgets { Config.faults = ManyIsNothing implies holds }
check Forgets for 3 but 9 steps expect 1
assert Undone { Config.faults = UndoForgets implies holds }
check Undone for 3 but 9 steps expect 1
assert Declares { Config.faults = DeclareShort implies holds }
check Declares for 3 but 9 steps expect 1
assert Raw { Config.faults = RawIgnored implies holds }
check Raw for 3 but 9 steps expect 1

// The model isn't empty: a commit with a short check that finds nothing, and a refusal.
run Accepts { no Config.faults and eventually (Active in on and Came in on and All not in on
  and Many not in on and some noted & now and commit) } for 3 but 9 steps expect 1
run Refuses { no Config.faults and eventually (Active in on and Came in on and All not in on
  and Many not in on and broken and giveUp) } for 3 but 9 steps expect 1
// What we have put off: SQL from outside breaks it, and nothing says so.
run FromOutside { no Config.faults and eventually (ActiveInFile in on and Open not in on
  and some file & Bad) } for 3 but 9 steps expect 1
