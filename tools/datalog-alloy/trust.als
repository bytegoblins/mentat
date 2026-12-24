module trust

// When do we answer from a stored result without looking at the rows it was made from?
//
// One relation, one stored result, two connections of ours (Db), and SQL by anybody else.
// The code: crates/datalog/src/seal.rs (the seal and its triggers), store.rs (is_right,
// rows_hash, kept_hash), transaction.rs (begin, commit, undo) and follow.rs.
//
// All rows of the relation at one time are a single atom (State). A stored result is
// right if it was made from the State that is there now. Hashes don't collide here, so
// a hash is the State that it is of.
//
// Nothing replays these traces on the engine. The tests that go with them are in
// crates/datalog/tests/it: connections.rs, and rows_that_change_on_the_side in hazards.rs.
//
// Left out: several relations or results, `match`, frozen relations, savepoints, foreign
// keys and second names (both are a "side effect" here), a failing COMMIT, that we look for
// missing triggers only if the schema's version changed, and somebody who takes our
// triggers away and puts the same ones back, which we don't notice.

sig State {}

abstract sig Seal {}
one sig Clean, Foreign, Ours extends Seal {}      // 0, 1 and 2 in _dl_seal
abstract sig Triggers {}
one sig Never, On, Gone extends Triggers {}       // Gone: somebody dropped them

// The file. Only the holder of the write lock changes it, so there is one copy, and
// another one to go back to.
abstract sig File {
  var rows: one State,        // the relation itself
  var stored: lone State,     // what the stored result was made from
  var made: lone State,       // ... and what _dl_stored says that it was made from
  var kept: lone State,       // the hash in _dl_rows
  var seal: one Seal,
  var triggers: one Triggers
}
one sig Now, Undo extends File {}

sig Db {
  var ready: lone Db,         // itself, if it takes the stored result for right
  var hash: lone State,       // the hash of the rows that it knows
  var readyBefore: lone Db,   // both, for undoing
  var hashBefore: lone State
}
var lone sig Holder in Db {}  // who is in a transaction
var sig Current in Db {}      // who has seen the last version of the catalog
// About the open transaction:
var lone sig Wrote, Written, Stranger, Lent, Raw, Scanned in Db {}

// What each check can switch off. The correct protocol has none of them.
abstract sig Fault {}
one sig IgnoredInsert,        // look for side effects only if we wrote a row ourselves
        NoSideEffects,        // never look for them
        SealNotRead,          // don't read the seal when a transaction starts
        LentNotNoticed,       // go on as before after SQL in the middle of a transaction
        RawForgotten,         // ... or after SQL as its last step
        DropNotNoticed,       // take the triggers for granted
        VersionNotRead,       // don't notice the commits of the other connection
        NoSeal,               // remember a result without making a seal for it
        KeptWhenWritten       // use _dl_rows for rows that we wrote to ourselves
  extends Fault {}
one sig Config { faults: set Fault }
pred without[f: Fault] { f not in Config.faults }

// ------------------------------------------------------------------- what stays

pred sameFile { all f: File | f.rows' = f.rows and f.stored' = f.stored and f.made' = f.made
  and f.kept' = f.kept and f.seal' = f.seal and f.triggers' = f.triggers }
pred sameUndo { Undo.rows' = Undo.rows and Undo.stored' = Undo.stored and Undo.made' = Undo.made
  and Undo.kept' = Undo.kept and Undo.seal' = Undo.seal and Undo.triggers' = Undo.triggers }
pred sameBefore { readyBefore' = readyBefore and hashBefore' = hashBefore }
pred sameOthers[d: Db] { all o: Db - d | o.ready' = o.ready and o.hash' = o.hash }
pred sameTx { Holder' = Holder and Raw' = Raw }

// ---------------------------------------------------------------- transactions

// Any file that nobody is writing to, opened by both just now. Starting from an empty one
// would need more steps to get anywhere interesting.
fact Init {
  Now.stored = Now.made
  Now.seal != Ours
  Now.triggers = Never implies Now.seal = Clean and no Now.kept
  (Now.triggers = On and Now.seal = Clean) implies Now.kept in Now.rows
  no ready + hash + readyBefore + hashBefore
  Undo.rows = Now.rows and Undo.seal = Clean and Undo.triggers = Never
  no Undo.stored + Undo.made + Undo.kept
  no Holder and no Wrote + Written + Stranger + Lent + Raw + Scanned
  Current = Db
}

// BEGIN, catch_up if the other one committed, and notice.
pred begin[d: Db] {
  no Holder and Holder' = d
  let forget = d not in Current and without[VersionNotRead],
      foreign = Now.triggers != Never and Now.seal != Clean and without[SealNotRead],
      gone = Now.triggers = Gone and without[DropNotNoticed] {
    (foreign or gone) implies Stranger' = d and Written' = d else no Stranger' + Written'
    (forget or foreign or gone) implies no d.ready' + d.hash'
      else (d.ready' = d.ready and d.hash' = d.hash)
  }
  Current' = Current + d
  // To go back to what was known before we noticed is what the code does. It notices again.
  d.readyBefore' = (d in Current => d.ready else none)
  d.hashBefore' = (d in Current => d.hash else none)
  all o: Db - d | o.readyBefore' = o.readyBefore and o.hashBefore' = o.hashBefore
  Undo.rows' = Now.rows and Undo.stored' = Now.stored and Undo.made' = Now.made
  Undo.kept' = Now.kept and Undo.seal' = Now.seal and Undo.triggers' = Now.triggers
  Now.rows' = Now.rows and Now.stored' = Now.stored and Now.made' = Now.made
  Now.kept' = Now.kept and Now.seal' = Now.seal and Now.triggers' = Now.triggers
  no Wrote' + Lent' + Raw' + Scanned'
  sameOthers[d]
}

// What d knows after notice_raw, at the start of each call inside the transaction.
fun knows[d: Db]: lone State { d in Lent and without[LentNotNoticed] => none else d.hash }
fun isReady[d: Db]: lone Db { d in Lent and without[LentNotNoticed] => none else d.ready }
pred strange[d: Db] { d in Stranger or (d in Lent and without[LentNotNoticed]) }
pred written[d: Db] { d in Written or (d in Lent and without[LentNotNoticed]) }

// kept_hash: can the hash in the file stand for the rows?
pred usesKept[d: Db] {
  no knows[d] and some Now.kept and not strange[d]
  written[d] implies not without[KeptWhenWritten]
  Now.triggers = On or (Now.triggers = Gone and not without[DropNotNoticed])
}
// rows_hash: what d takes for the hash of the rows. If it reads them, it is right.
fun believed[d: Db]: one State {
  some knows[d] => knows[d] else (usesKept[d] => Now.kept else Now.rows)
}
pred scans[d: Db] { no knows[d] and not usesKept[d] }

// A question that needs the stored result.
pred ask[d: Db] {
  d = Holder
  let right = some isReady[d] or (some Now.made and Now.made = believed[d]) {
    right implies (Now.stored' = Now.stored and Now.made' = Now.made and Wrote' = Wrote)
      else (Now.stored' = Now.rows and Now.made' = believed[d] and Wrote' = d)
    // If it is ready, nobody looks at the hash.
    some isReady[d] implies (d.hash' = knows[d] and Scanned' = Scanned) else {
      d.hash' = believed[d]
      scans[d] implies Scanned' = d else Scanned' = Scanned
    }
  }
  d.ready' = d
  strange[d] implies Stranger' = d else no Stranger'
  written[d] implies Written' = d else no Written'
  no Lent'
  Now.rows' = Now.rows and Now.kept' = Now.kept
  Now.seal' = Now.seal and Now.triggers' = Now.triggers
  sameUndo and sameBefore and sameOthers[d] and sameTx and Current' = Current
}

// We write. `direct`: the rows with only what we know of. A trigger may do more to them,
// also if we wrote nothing (direct = Now.rows).
pred write[d: Db] {
  d = Holder
  some direct: State {
    let side = Now.rows' != direct,
        wrote = direct != Now.rows,
        seen = side and without[NoSideEffects] and (wrote or without[IgnoredInsert]),
        // check_stores, before the first change
        ready0 = some isReady[d] or (some Now.made and Now.made = believed[d]) {
      wrote or side
      seen implies {
        no d.ready' + d.hash'
        Stranger' = d and Written' = d
        Now.stored' = Now.stored and Now.made' = Now.made
      } else {
        strange[d] implies Stranger' = d else no Stranger'
        (wrote or written[d]) implies Written' = d else no Written'
        // Follow: add to the stored result what we wrote.
        (ready0 and wrote) implies {
          d.ready' = d and d.hash' = direct
          Now.stored' = direct and Now.made' = direct
        }
        (ready0 and not wrote) implies {
          d.ready' = d and d.hash' = believed[d]
          Now.stored' = Now.stored and Now.made' = Now.made
        }
        not ready0 implies {
          no d.ready' + d.hash'
          Now.stored' = Now.stored and Now.made' = Now.made
        }
      }
      (wrote or seen) implies Wrote' = d else Wrote' = Wrote
    }
  }
  Now.seal' = (Now.triggers = Never => Now.seal else Ours)
  Now.kept' = Now.kept and Now.triggers' = Now.triggers
  no Lent' and Scanned' = Scanned
  sameUndo and sameBefore and sameOthers[d] and sameTx and Current' = Current
}

// The caller's own SQL in the middle of our transaction (tx.conn()).
pred raw[d: Db] {
  d = Holder
  Now.rows' != Now.rows
  Now.seal' = (Now.triggers = On and Now.seal = Clean => Foreign else Now.seal)
  Raw' = d and Lent' = d
  Now.stored' = Now.stored and Now.made' = Now.made and Now.kept' = Now.kept
  Now.triggers' = Now.triggers
  ready' = ready and hash' = hash and Holder' = Holder and Current' = Current
  Wrote' = Wrote and Written' = Written and Stranger' = Stranger and Scanned' = Scanned
  sameUndo and sameBefore
}

// settle and commit_all.
pred commit[d: Db] {
  d = Holder and no Holder'
  Now.rows' = Now.rows and Now.stored' = Now.stored and Now.made' = Now.made
  d in Raw implies {
    without[RawForgotten] implies {
      no d.ready' + d.hash' + Now.kept'
      Now.seal' = (Now.triggers = Never => Now.seal else Foreign)
      Now.triggers' = Now.triggers
    } else {
      d.ready' = d.ready and d.hash' = d.hash and Now.kept' = Now.kept
      Now.seal' = Now.seal and Now.triggers' = Now.triggers
    }
    Current' = d
  } else {
    // Without a seal, and with the rows read in this transaction: make one. Rows that were
    // read earlier are compared again (same_hash).
    let writes = some Wrote or Now.seal = Ours,
        missing = Now.triggers != On and
          not (Now.triggers = Gone and not without[DropNotNoticed]),
        make = missing and some d.hash and (writes or d in Scanned) and without[NoSeal],
        fits = d in Scanned or d.hash = Now.rows {
      make implies {
        fits implies {
          Now.triggers' = On and Now.seal' = Clean and Now.kept' = d.hash
          d.ready' = d.ready and d.hash' = d.hash
        } else {
          Now.triggers' = Now.triggers and Now.seal' = Foreign
          no d.ready' + d.hash' + Now.kept'
        }
        Current' = d
      } else {
        Now.triggers' = Now.triggers
        writes implies {
          Now.seal' = (missing and Now.triggers = Gone => Foreign else Clean)
          Now.kept' = (some d.hash => d.hash else (d in Written => none else Now.kept))
        } else (Now.seal' = Now.seal and Now.kept' = Now.kept)
        d.ready' = d.ready and d.hash' = d.hash
        (some Wrote) implies Current' = d else Current' = Current
      }
    }
  }
  no Wrote' + Written' + Stranger' + Lent' + Raw' + Scanned'
  sameUndo and sameBefore and sameOthers[d]
}

pred rollback[d: Db] {
  d = Holder and no Holder'
  Now.rows' = Undo.rows and Now.stored' = Undo.stored and Now.made' = Undo.made
  Now.kept' = Undo.kept and Now.seal' = Undo.seal and Now.triggers' = Undo.triggers
  d.ready' = d.readyBefore and d.hash' = d.hashBefore
  no Wrote' + Written' + Stranger' + Lent' + Raw' + Scanned'
  Current' = Current
  sameUndo and sameBefore and sameOthers[d]
}

// ------------------------------------------------------------------- the others

// SQL while no transaction of ours is open. Our triggers note it, if they are there.
pred foreign {
  no Holder and Now.rows' != Now.rows
  Now.seal' = (Now.triggers = On and Now.seal = Clean => Foreign else Now.seal)
  Now.triggers' = Now.triggers
  idle
}
pred dropTriggers {
  no Holder and Now.triggers = On and Now.triggers' = Gone
  Now.rows' = Now.rows and Now.seal' = Now.seal
  idle
}
pred idle {
  Now.stored' = Now.stored and Now.made' = Now.made and Now.kept' = Now.kept
  ready' = ready and hash' = hash and Current' = Current and Holder' = Holder
  no Wrote' + Written' + Stranger' + Lent' + Raw' + Scanned'
  sameUndo and sameBefore
}
// The program ends, or crashes, and starts again.
pred reopen[d: Db] {
  no d.ready' + d.hash' + Holder'
  (d = Holder) implies {
    Now.rows' = Undo.rows and Now.stored' = Undo.stored and Now.made' = Undo.made
    Now.kept' = Undo.kept and Now.seal' = Undo.seal and Now.triggers' = Undo.triggers
  } else {
    no Holder
    Now.rows' = Now.rows and Now.stored' = Now.stored and Now.made' = Now.made
    Now.kept' = Now.kept and Now.seal' = Now.seal and Now.triggers' = Now.triggers
  }
  no Wrote' + Written' + Stranger' + Lent' + Raw' + Scanned'
  Current' = Current + d
  sameUndo and sameBefore and sameOthers[d]
}
pred nothing {
  sameFile and sameBefore
  ready' = ready and hash' = hash and Current' = Current and Holder' = Holder
  Wrote' = Wrote and Written' = Written and Stranger' = Stranger
  Lent' = Lent and Raw' = Raw and Scanned' = Scanned
}

fact Steps {
  always (nothing or foreign or dropTriggers or
    some d: Db | begin[d] or ask[d] or write[d] or raw[d] or commit[d] or rollback[d] or reopen[d])
}

// ------------------------------------------------------------------- the claims

// Whoever asks gets what the rows say.
pred answersRight { always all d: Db | ask[d] implies after (Now.stored = Now.rows) }

assert Right { no Config.faults implies answersRight }
check Right for 3 State, 2 Db, 8 steps expect 0

// Each of these has been a bug, or would be one if somebody took that part out.
check IgnoredInsertCheck { Config.faults = IgnoredInsert implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check NoSideEffectsCheck { Config.faults = NoSideEffects implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check SealNotReadCheck { Config.faults = SealNotRead implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check LentNotNoticedCheck { Config.faults = LentNotNoticed implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check RawForgottenCheck { Config.faults = RawForgotten implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check DropNotNoticedCheck { Config.faults = DropNotNoticed implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check VersionNotReadCheck { Config.faults = VersionNotRead implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check NoSealCheck { Config.faults = NoSeal implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1
check KeptWhenWrittenCheck { Config.faults = KeptWhenWritten implies answersRight }
  for 3 State, 2 Db, 8 steps expect 1

// The point of all this: a new connection answers without reading the rows. If this
// weren't possible, the claim above could hold for no good reason.
run Reuse {
  no Config.faults
  eventually (some d: Db | reopen[d] and Now.rows != Undo.rows and
    after (begin[d] and after (usesKept[d] and ask[d] and Wrote' = Wrote)))
} for 3 State, 2 Db, 8 steps expect 1
// And a result that we follow stays ready for the next transaction.
run Follow {
  no Config.faults
  eventually (some d: Db | write[d] and some d.ready' and
    after (commit[d] and after (begin[d] and after (some isReady[d] and ask[d]))))
} for 3 State, 2 Db, 8 steps expect 1
