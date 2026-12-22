function fib(k) {
  if (k <= 1) return k;
  return fib(k - 1) + fib(k - 2);
}

function bench(n) {
  let acc = 0;
  for (let i = 0; i < n; i++) {
    acc += fib(8 + (i & 3));
  }
  return acc;
}
