set -u
./target/debug/ae-shell window /tmp/base-probe.html --timeout-ms 7000 > /tmp/base-probe2.out 2>&1 &
W=$!
sleep 2
AE=$(pgrep -f "target/debug/ae-shell window" | head -1)
KIDS=$(pgrep -P "$AE" | tr '\n' ' ')
echo "host=$AE children=$KIDS"
for i in 1 2 3; do
  printf "t=%s host=%-5s " "$i" "$(ps -o %cpu= -p "$AE" | tr -d ' ')"
  for k in $KIDS; do printf "child%s=%-5s " "$k" "$(ps -o %cpu= -p "$k" | tr -d ' ')"; done; echo
  sleep 1
done
wait $W; echo "frames=$(grep -c . /dev/null; grep frames_presented /tmp/base-probe2.out)"
