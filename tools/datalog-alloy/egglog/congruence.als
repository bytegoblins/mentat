module congruence

// Ground terms. f and g have no implicit applications outside this universe.
sig Term {}
one sig Input {
  links, alternative: Term -> Term,
  f, g: Term -> lone Term
}
fun eq[r: Term -> Term]: Term -> Term {
  (Term -> Term) & *(r + ~r)
}
fun consequences[r: Term -> Term]: Term -> Term {
  (~(Input.f)).r.(Input.f) + (~(Input.g)).r.(Input.g)
}
fun pass[r: Term -> Term]: Term -> Term { eq[r + consequences[r]] }
fun start: Term -> Term { eq[Input.links] }
fun result: Term -> Term { pass[pass[pass[start]]] }

// Independent specification using quantified pairs. No closure facts on result.
pred respects[r, op: Term -> Term] {
  all a,b: Term | a->b in r implies (a.op -> b.op) in r
}
pred closed[r: Term -> Term] {
  (iden & (Term -> Term)) in r
  ~r in r
  r.r in r
  Input.links in r
  respects[r, Input.f]
  respects[r, Input.g]
}
run Collision { some consequences[start] - start } for 4 expect 1
run ProperAlternative { closed[Input.alternative] and Input.alternative != Term -> Term and some Input.links - iden } for 4 expect 1
assert Complete { closed[result] }
check Complete for 4 expect 0
assert Least { closed[Input.alternative] implies result in Input.alternative }
check Least for 4 expect 0
assert Stable { pass[result] = result }
check Stable for 4 expect 0
assert Overmerge { closed[Input.alternative] implies (Term -> Term) in Input.alternative }
check Overmerge for exactly 2 Term expect 1

// Pin six distinct terms, allowing renaming. The expected output is absent from the input.
pred cascade {
  some disj a,b,x,y,p,q: Term {
    Input.links = a->b
    Input.f = a->x + b->y
    Input.g = x->p + y->q
  }
}
run SixTerms { cascade } for exactly 6 Term expect 1
assert MissParent { cascade implies closed[pass[start]] }
check MissParent for exactly 6 Term expect 1
assert TwoPasses { cascade implies closed[pass[pass[start]]] }
check TwoPasses for exactly 6 Term expect 0
