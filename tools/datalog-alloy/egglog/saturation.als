module saturation

// No fresh terms. One ground unary function and the rule
// x ≡ k :- p(x), q(x).   Matches and function keys are modulo equality.
sig T {}
one sig Inp {
  links, alt: T -> T,
  f: T -> lone T,
  p,q: set T,
  k: one T
}
fun equate[r: T -> T]: T -> T { (T -> T) & *(r + ~r) }
fun initial: T -> T { equate[Inp.links] }
fun rebuild[r: T -> T]: T -> T { (~(Inp.f)).r.(Inp.f) }
fun fire[r: T -> T]: T -> T { ((Inp.p.r) & (Inp.q.r)) -> Inp.k }
fun advance[r: T -> T]: T -> T { equate[r + rebuild[r] + fire[r]] }
fun finish: T -> T { advance[advance[advance[initial]]] }

pred model[r: T -> T] {
  (iden & (T -> T)) + Inp.links in r
  ~r + r.r in r
  all x,y: T | x->y in r implies (
    (x.(Inp.f) -> y.(Inp.f)) in r and
    ((x in Inp.p and y in Inp.q) implies x->Inp.k in r))
}
run Interaction {
  no fire[initial] - initial
  some fire[advance[initial]] - advance[initial]
} for 4 expect 1
run Unfinished { some advance[initial] - initial } for 4 expect 1
run ProperModel { model[Inp.alt] and some Inp.links - iden and Inp.alt != T->T } for 4 expect 1
assert Saturated { model[finish] and finish = advance[finish] }
check Saturated for 4 expect 0
assert Least { model[Inp.alt] implies finish in Inp.alt }
check Least for 4 expect 0
// One arbitrary pending pair, as opposed to a synchronous whole round.
one sig Work { state: T -> T, x,y: one T }
pred enabled {
  Work.state = equate[Work.state]
  initial in Work.state
  Work.x->Work.y in (fire[Work.state] + rebuild[Work.state]) - Work.state
}
fun nextState: T -> T { equate[Work.state + Work.x->Work.y] }
run Pending { enabled and model[Inp.alt] and Work.state in Inp.alt } for 4 expect 1
assert Progress { enabled implies (Work.state in nextState and some nextState - Work.state) }
check Progress for 4 expect 0
assert SafeChoice { (enabled and model[Inp.alt] and Work.state in Inp.alt) implies nextState in Inp.alt }
check SafeChoice for 4 expect 0
assert NoPending {
  (Work.state = equate[Work.state] and initial in Work.state and
   no (fire[Work.state] + rebuild[Work.state]) - Work.state) implies model[Work.state]
}
check NoPending for 4 expect 0
assert RebuildIsEnough {
  let r = equate[initial + rebuild[initial]] |
    (no fire[initial] - initial and no rebuild[r] - r) implies model[r]
}
check RebuildIsEnough for 4 expect 1
assert BudgetImpliesDone { model[advance[initial]] }
check BudgetImpliesDone for 4 expect 1
