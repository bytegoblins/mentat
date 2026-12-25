module extraction

// At most three e-classes. Each class can contain a leaf and any binary nodes.
// Tree cost counts both child occurrences, even when they share a class.
sig Class {}
one sig Graph {
  root: one Class,
  leaf: set Class,
  nodes: Class -> Class -> Class
}
fun seeds: Class -> Int { Graph.leaf -> 1 }
fun extend[prev: Class -> Int]: Class -> Int {
  { c: Class, cost: Int |
    cost = min[seeds[c] + { n: Int |
      some a,b: Class |
        a->b in Graph.nodes[c] and some prev[a] and some prev[b] and
        n = add[1,add[prev[a],prev[b]]]
    }]
  }
}
fun stepOne: Class -> Int { extend[seeds] }
fun costs: Class -> Int { extend[stepOne] }

// A competing finite DAG with tree cost and no unreachable choices.
one sig Alt {
  used, literals: set Class,
  l,r: Class -> lone Class,
  score: Class -> lone Int
}
pred witness {
  Alt.used = Graph.root.*(Alt.l + Alt.r)
  Alt.literals in Graph.leaf & Alt.used
  no iden & ^(Alt.l + Alt.r)
  no (Class - Alt.used).(Alt.l + Alt.r + Alt.score)
  all c: Alt.literals | no c.(Alt.l + Alt.r) and c.(Alt.score) = 1
  all c: Alt.used - Alt.literals {
    let a = c.(Alt.l), b = c.(Alt.r) {
      some a and some b
      a->b in Graph.nodes[c]
      c.(Alt.score) = add[1,add[a.(Alt.score),b.(Alt.score)]]
    }
  }
}
// A reported cost must bottom out at leaves. Positive child costs decrease.
pred justified[c: Class] {
  let n = costs[c] |
    one n and n > 0 and (
      (n = 1 and c in Graph.leaf) or
      (some a,b: Class | a->b in Graph.nodes[c] and
        some costs[a] and some costs[b] and
        costs[a] < n and costs[b] < n and
        n = add[1,add[costs[a],costs[b]]]))
}
run CyclicLeaf { Graph.root in Graph.leaf and Graph.root->Graph.root in Graph.nodes[Graph.root] } for 3 Class, 5 Int expect 1
run OnlyCycle { no Graph.leaf and Graph.root->Graph.root in Graph.nodes[Graph.root] } for 3 Class, 5 Int expect 1
run DepthTwo { witness and Alt.score[Graph.root] = 7 } for 3 Class, 5 Int expect 1
run SelfChoice {
  Graph.root in Graph.leaf
  Graph.root->Graph.root in Graph.nodes[Graph.root]
  Alt.l[Graph.root] = Graph.root
  Alt.r[Graph.root] = Graph.root
} for 3 Class, 5 Int expect 1
assert Valid { all c: Class | some costs[c] implies justified[c] }
check Valid for 3 Class, 5 Int expect 0
assert Optimal {
  witness implies (one costs[Graph.root] and costs[Graph.root] <= Alt.score[Graph.root])
}
check Optimal for 3 Class, 5 Int expect 0
assert CycleAlone { no Graph.leaf implies no costs }
check CycleAlone for 3 Class, 5 Int expect 0
assert StopEarly { witness implies some stepOne[Graph.root] }
check StopEarly for 3 Class, 5 Int expect 1
assert AnyWitnessOptimal { witness implies Alt.score[Graph.root] = costs[Graph.root] }
check AnyWitnessOptimal for 3 Class, 5 Int expect 1
// Faulty extractor always selects an available binary alternative before a leaf.
assert PreferSelf {
  (Graph.root in Graph.leaf and some Graph.nodes[Graph.root] and
   Alt.l[Graph.root]->Alt.r[Graph.root] in Graph.nodes[Graph.root] and
   some Alt.l[Graph.root] and some Alt.r[Graph.root]) implies
    Graph.root not in Graph.root.(Alt.l + Alt.r)
}
check PreferSelf for 3 Class, 5 Int expect 1
