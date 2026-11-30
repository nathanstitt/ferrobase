#!/bin/sh
# run-10.sh "<command>" — runs a test command 10 times; prints the time of each run and the pass count.
# A failure is data: do not run again to get a better number.
pass=0
for i in 1 2 3 4 5 6 7 8 9 10; do
    start=$(date +%s)
    if sh -c "$1" > /tmp/run-$i.log 2>&1; then pass=$((pass + 1)); result=pass; else result=FAIL; fi
    echo "run $i: $(( $(date +%s) - start )) s $result"
done
echo "passed: $pass/10"
