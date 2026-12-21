PW1_TOOLS_VERSION = 1
PW1_TOOLS_SITE = $(BR2_EXTERNAL_PW1_USERSPACE_PATH)/package/pw1-tools/src
PW1_TOOLS_SITE_METHOD = local
PW1_TOOLS_LICENSE = GPL-2.0-only

define PW1_TOOLS_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/pw1-wifi $(TARGET_DIR)/usr/sbin/pw1-wifi
	$(INSTALL) -D -m 0755 $(@D)/pw1-frontlight $(TARGET_DIR)/usr/sbin/pw1-frontlight
endef

$(eval $(generic-package))
