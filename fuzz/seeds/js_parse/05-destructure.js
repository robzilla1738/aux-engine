let {a: [b = 1, {c} = {}] = [], ...r} = v;
[obj.x, obj["y"], obj?.z] = [1, 2, 3];
({ p = 1 } = q);
for (const [k, v] of m) ;
