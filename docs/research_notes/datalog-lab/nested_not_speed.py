import subprocess,sys,statistics,time,os
dl=sys.argv[1]; d=sys.argv[2]
n=20000
setup=""".rel emp(id: int, dept: int, pay: int) key id
.rel friend(a: emp, b: emp)
.rel phone(emp: emp, n: int, v: int) key emp, n
.rel blocked(id: emp) key id
"""+" ".join(f"emp({i}, {i%50}, {i*7%1000}). friend({i}, {(i*13+5)%n}). friend({i}, {(i*31+7)%n}). phone({i}, 1, {i%7}). phone({i}, 2, {i%11})." for i in range(n))+" ".join(f" blocked({i})." for i in range(0,n,40))
open(d+'/b1.dl','w').write(setup)
db=d+'/bench_'+os.path.basename(dl)+'.db'
for e in ('','-wal','-shm'):
    if os.path.exists(db+e): os.remove(db+e)
subprocess.run([dl,db,d+'/b1.dl'],check=True,capture_output=True)
qs={
 'one table':'c(count()) :- emp(E, _, P), not (phone(E, _, V), V > 5). ?- c(X).',
 'two tables':'c(count()) :- emp(E, _, P), not (friend(E, B), blocked(B)). ?- c(X).',
 'same department':'c(count()) :- emp(E, D, P), not (emp(_, D, Q), Q > 990). ?- c(X).',
 'one row':'?- emp(77, _, P), not (friend(77, B), blocked(B)).',
 'few rows':'c(count()) :- blocked(E), not (friend(E, B), blocked(B)). ?- c(X).',
 'every':'c(count()) :- blocked(E), not (friend(E, B), not (phone(B, _, V), V > 2)). ?- c(X).',
 'plain not':'c(count()) :- emp(E, _, _), not blocked(E). ?- c(X).',
 'or':'c(count()) :- emp(E, D, P), not (blocked(E) or P < 100). ?- c(X).',
}
for k,(name,q) in enumerate(qs.items()):
    q=q.replace('c(count())',f'c{k}(count()) :- w{k}(_). w{k}(E)').replace('c(X)',f'c{k}(X)')
    rule,ask=(q.split(' ?- ')+[''])[:2] if ' ?- ' in q else ('',q[3:])
    open(d+'/q.dl','w').write(rule+'\n:time\n'+(':probe\n' if len(sys.argv)>3 else '')+('?- '+ask+'\n:check\n')*9)
    r=subprocess.run([dl,db,d+'/q.dl'],capture_output=True,text=True,timeout=120)
    t=[float(l.strip('() ms')) for l in r.stdout.splitlines() if l.endswith(' ms)')]
    a=[l for l in r.stdout.splitlines() if l.startswith(('X =','P ='))]
    print(f"{name:16} {statistics.median(t[2:] or [0]):8.2f} ms  {set(a)} {r.stderr[:200]}")
