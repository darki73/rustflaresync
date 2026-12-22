#!/bin/sh
# Renders the operator example against this checkout's deploy/ base (as a consumer would: hashed ConfigMap) and checks
# that kustomize's name rewriting left the Lease permission intact and wired the generated ConfigMap.
set -eu
root="$(cd "$(dirname "$0")/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp -r "$root/examples/kubernetes/operator" "$work/operator"
cp -r "$root/deploy" "$work/deploy"
sed -i "s#github.com/darki73/rustflaresync//deploy?ref=v[0-9.]*#../deploy#" "$work/operator/kustomization.yaml"
kubectl kustomize --load-restrictor LoadRestrictionsNone "$work/operator" > "$work/render.yaml"
names="$(awk '/^kind: Role$/{r=1} r&&/resourceNames:/{getline; print; r=0}' "$work/render.yaml" | tr -d ' -')"
[ "$names" = "rustflaresync" ] || { echo "Lease permission names '$names', expected 'rustflaresync'"; exit 1; }
grep -Eq "configMap:$|name: rustflaresync-config-[a-z0-9]{10}$" "$work/render.yaml" || { echo "the Deployment does not mount the generated ConfigMap"; exit 1; }
grep -Eq "^  name: rustflaresync-config-[a-z0-9]{10}$" "$work/render.yaml" || { echo "no hashed rustflaresync-config ConfigMap"; exit 1; }
echo "render check passed (Lease permission intact, hashed ConfigMap mounted)"
