# Exercised by the kernel selftest (stdout/stderr captured through a pipe).
echo hello world
echo one two three | wc
mkdir /tmp/d
echo data > /tmp/d/a
cat /tmp/d/a
cp /tmp/d/a /tmp/d/b
mv /tmp/d/b /tmp/d/c
ls /tmp/d
echo more >> /tmp/d/a
cat /tmp/d/a | wc
wc < /tmp/d/a
ls /nonexistent
echo status $?
rm -r /tmp/d
ls /tmp
sleep 100 &
kill $!
wait
echo done
head -n 1 /etc/motd
cat /etc/motd | head -n 1 | tail -n 1
yes | head -n 2
yes | head -c 4 | wc -c
head /nonexistent
X=5
echo "x is $X" 'single $X'
nosuchcmd
echo $?
cd /sys
pwd
cd ..
pwd
ps | grep -c PID
