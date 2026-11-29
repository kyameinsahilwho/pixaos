# PixaOS boot tweaks - run as root by init.bigfish.rc on sys.boot_completed=1
# remove this file to undo (values return to stock on next boot)
echo 100 > /proc/sys/vm/swappiness
echo 60 > /proc/sys/vm/vfs_cache_pressure
echo 2-3 > /dev/cpuset/background/cpus
date > /data/local/nlsu/last_run
exit 0
