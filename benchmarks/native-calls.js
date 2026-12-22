function add(a, b) { return a + b }
function inc(x) { return x + 1 }
function dec(x) { return x - 1 }
function run(n) {
    let s = 0;
    for (let i = 0; i < n; i++) s = add(s, 1);
    if (s !== n) throw "add";
    for (let i = 0; i < n; i++) {
        const g = i & 1 ? inc : dec;
        s = g(s);
    }
    if (s !== n) throw "inc/dec";
    return 42;
}
run(200000)
