# Sourced by the image's /run.sh before dCache starts (as /dcache.init.d/00-init.sh).
export JAVA=/usr/bin/java
/opt/dcache/bin/dcache database update
/opt/dcache/bin/chimera -e - <<CHIMERA
writetag / OSMTemplate "StoreName test"
writetag / sGroup "default"
mkdir /data
chmod 0777 /data
CHIMERA
