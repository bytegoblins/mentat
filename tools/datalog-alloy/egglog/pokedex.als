module pokedex

// Abstract two methods, two moves, two versions. Level 0 is a machine marker.
abstract sig Method {}
one sig Natural, Machine extends Method {}
sig Move, Version, Species, Group {}
one sig Dex {
  version: one Version,
  levels: Version -> Move -> set Int,
  teaches: Version -> Move,
  groups: Species -> Group
}
fact PositiveFixtureLevels {
  all v: Version, m: Move, l: Dex.levels[v][m] | l > 0
}
fun methods[v: Version, m: Move]: set Method {
  (some Dex.levels[v][m] => Natural else none) +
  (v->m in Dex.teaches => Machine else none)
}
fun q3[v: Version, m: Move]: set Int {
  Dex.levels[v][m] + (v->m in Dex.teaches => 0 else none)
}
fun both: set Move {
  {m: Move | some Dex.levels[Dex.version][m] and Dex.version->m in Dex.teaches}
}
fun share: Species -> Species { (Dex.groups).~(Dex.groups) }
run TwoRoutes { some both } for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
run DifferentVersions {
  some disj a,b: Version, m: Move | some Dex.levels[a][m] and b->m in Dex.teaches and a->m not in Dex.teaches
} for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
run Bridge { some disj a,b,c: Species | a->b + b->c in share and a->c not in share } for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
assert MethodSet { both = {m: Move | methods[Dex.version,m] = Method} }
check MethodSet for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 0
assert MixLevels {
  all m: both | min[q3[Dex.version,m]] = min[Dex.levels[Dex.version][m]]
}
check MixLevels for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
assert ForgetVersion {
  all m: Move | (some Dex.levels[Dex.version][m] and some (Dex.teaches).m) implies m in both
}
check ForgetVersion for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
assert GroupIdentity { share.share in share }
check GroupIdentity for 3 but 2 Move, 2 Version, 2 Group, 4 Int expect 1
