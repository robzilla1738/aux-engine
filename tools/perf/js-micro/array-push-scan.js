function bench(n) {
  const arr = [];
  for (let i = 0; i < n; i++) {
    arr.push(i & 255);
  }
  let acc = 0;
  for (let i = 0; i < arr.length; i++) {
    acc += arr[i];
  }
  for (let i = 0; i < arr.length; i++) {
    acc += arr[i] & 15;
  }
  for (let i = 0; i < arr.length; i++) {
    acc ^= arr[i];
  }
  return acc;
}
