function bench(n) {
  const objs = [
    { a: 1, b: 2, c: 3 },
    { a: 4, b: 5, c: 6 },
    { a: 7, b: 8, c: 9 },
    { a: 10, b: 11, c: 12 },
  ];
  let acc = 0;
  for (let i = 0; i < n; i++) {
    const o = objs[i & 3];
    acc += o.a + o.b + o.c;
  }
  return acc;
}
