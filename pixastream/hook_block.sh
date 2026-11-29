# >>> pixastream (Miracast sink advertises 720p30) >>>
# Bind-mounts a same-length patched /system/lib/libhiwfd.so (wfd_video_formats 1080p30 -> 720p30).
# No system partition write. Kill switch: touch /data/vendor/pixastream/disabled (takes effect next boot).
PS=/data/vendor/pixastream
if [ -f $PS/libhiwfd.so ] && [ ! -L $PS/libhiwfd.so ] && [ -O $PS/libhiwfd.so ] && [ ! -e $PS/disabled ] && ! grep -q ' /system/lib/libhiwfd.so ' /proc/self/mountinfo; then
  chcon u:object_r:system_lib_file:s0 $PS/libhiwfd.so
  mount -o bind $PS/libhiwfd.so /system/lib/libhiwfd.so && mount -o remount,bind,ro /system/lib/libhiwfd.so
fi
unset PS
# <<< pixastream <<<
