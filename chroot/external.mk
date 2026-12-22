include $(sort $(wildcard $(BR2_EXTERNAL_PW1_USERSPACE_PATH)/package/*/*.mk))
# Buildroot assumes every Cortex-A8 has NEON. The EY21 advertises VFPv3
# without NEON. The default libpng row filter faults on the Matchbox icons.
LIBPNG_CFLAGS = $(TARGET_CFLAGS)
LIBPNG_CONF_OPTS := $(filter-out --enable-arm-neon,$(LIBPNG_CONF_OPTS)) --disable-arm-neon
PIXMAN_CONF_OPTS := $(filter-out -Dneon=enabled,$(PIXMAN_CONF_OPTS)) -Dneon=disabled
JPEG_TURBO_CONF_OPTS := $(filter-out -DWITH_SIMD=ON,$(JPEG_TURBO_CONF_OPTS)) -DWITH_SIMD=OFF
WEBP_CONF_OPTS += --disable-neon
LIBOPENSSL_TARGET_ARCH := linux-armv4 no-asm
