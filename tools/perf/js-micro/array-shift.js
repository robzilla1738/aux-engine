function bench(n) {
  const arr = [];
  for (let i = 0; i < n; i++) {
    arr.push(i & 255);
  }
  let acc = 0;
  while (arr.length > 0) {
    acc += arr.shift();
  }
  return acc;
}
