/// <reference types="node" />
// DIAGNOSTIC ONLY (draft PR, never merged): upstream #39913's batch-fsync reproduction, in variants.
import { spawnSync } from "node:child_process";

const script = String.raw`
set +e
sw_vers | head -3; git --version
variant() {
  name=$1; pack=$2; quarantine=$3
  for i in 1 2 3; do
    d=$(mktemp -d); cd "$d"; git init -q r; cd r
    git -c user.name=a -c user.email=a@example.invalid commit -q --allow-empty -m i
    git config core.bigFileThreshold 1m
    head -c 2097152 /dev/urandom > big.bin
    priv=$PWD/.git/objects/tmp_objdir-priv; mkdir "$priv"
    [ "$pack" = yes ] && mkdir "$priv/pack"
    if [ "$quarantine" = yes ]; then
      GIT_OBJECT_DIRECTORY=$priv GIT_ALTERNATE_OBJECT_DIRECTORIES=$PWD/.git/objects GIT_QUARANTINE_PATH=$priv GIT_INDEX_FILE=$PWD/idx \
        git -c core.fsync=objects -c core.fsyncMethod=batch add -A > out.txt 2>&1
    else
      GIT_OBJECT_DIRECTORY=$priv GIT_INDEX_FILE=$PWD/idx \
        git -c core.fsync=objects -c core.fsyncMethod=batch add -A > out.txt 2>&1
    fi
    code=$?
    echo "$name run $i: exit $code; $(sed "s|$d||g" out.txt | head -2 | tr '\n' ' ')"
    cd /; rm -rf "$d"
  done
}
variant "no-pack" no no
variant "pack" yes no
variant "no-pack+quarantine" no yes
variant "pack+quarantine" yes yes
`;
spawnSync("bash", ["-c", script], { stdio: "inherit" });
process.exit(1);
