module terms

// Two primitive sorts, with identity assertions on Person or Expr only.
// The constructor is an ordered binary expression. Nodes may share children.
abstract sig Term {}
sig Person, Expr extends Term {}
sig App in Expr { first, second: one Expr }
one sig Input { links: Term -> Term }
fact Source {
  Input.links in Person->Person + Expr->Expr
  no iden & ^(first + second)
  all disj a,b: App | a.first != b.first or a.second != b.second
}
fun start: Term -> Term { (Term -> Term) & *(Input.links + ~(Input.links)) }
fun collisions: App -> App {
  { a,b: App | a.first->b.first in start and a.second->b.second in start }
}
fun rebuilt: Term -> Term { (Term -> Term) & *(start + collisions) }
run Shared { some disj a,b: App | a.first = b.first and a.second != b.second } for 5 expect 1
run SelfReference { some a: App | a->a.first in Input.links } for 4 expect 1
run EqualChildren { some collisions - start } for 5 expect 1
run MixedSorts { some Person and some App and some Input.links - iden } for 5 expect 1
run DifferentRight { some disj a,b: App | a.first = b.first and a.second->b.second not in start } for 5 expect 1
assert Typed { rebuilt in Person->Person + Expr->Expr }
check Typed for 5 expect 0
assert FirstOnly {
  all a,b: App | a.first->b.first in start implies a->b in rebuilt
}
check FirstOnly for 5 expect 1
assert Backwards {
  all a,b: App | a->b in start implies a.first->b.first in start
}
check Backwards for 5 expect 1
assert NoClassCycles { no iden & (rebuilt.(first + second)) }
check NoClassCycles for 4 expect 1
