module address_book

// Same universe as the frozen target table. The atom names are adapter keys.
abstract sig Target {}
abstract sig Name extends Target {}
abstract sig Alias extends Name {}
abstract sig Address extends Target {}
one sig Desk, Spare extends Alias {}
one sig Team extends Name {}
one sig Ada, Jo extends Address {}

fun resolved[r: Name -> Target]: Name -> Address {
  ^r & (Name -> Address)
}

// Reachable states of the single-edit model. A name used as a target has
// its own binding. An address is terminal. Unused names may be unbound.
pred valid[r: Name -> Target] {
  no iden & ^r
  all a: Alias | lone a.r
  (Name.r & Name) in r.Target
}

one sig Book {
  link: Name -> Target,
  lookup: Name -> Address,
  additions, removals: Name -> Target
}

// Compute whole relations, so an omitted answer is observable too.
fact Contract {
  let r = Book.link {
    valid[r]
    Book.lookup = resolved[r]
    Book.additions = { n: Name, t: Target |
      (t in Address or some t.(resolved[r])) and valid[r + (n -> t)] }
    // Match can_delete: a missing pair is not an actionable deletion.
    Book.removals = { n: Name, t: Target |
      n -> t in r and (no r.n or some n.r - t) }
  }
}

run Cases {} for 5 expect 1

// Independently compare edit preconditions with validity of the entire result.
assert Edits {
  all n: Name, t: Target | let p = n -> t, r = Book.link {
    (p in Book.additions) iff valid[r + p]
    (p in Book.removals) iff (p in r and valid[r - p])
  }
}
check Edits for 5 expect 0

assert ListedResolve {
  (Book.link).Target = (Book.lookup).Address
}
check ListedResolve for 5 expect 0

// A negative control for an implementation that only checks listed names.
assert ListedIsEnough {
  all r: Name -> Target |
    (no iden & ^r and (all a: Alias | lone a.r) and r.Target = (resolved[r]).Address)
      implies valid[r]
}
check ListedIsEnough for 5 expect 1
