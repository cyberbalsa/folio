################################################################################
#
# netsurf-folio
#
################################################################################

NETSURF_FOLIO_VERSION = 3.11
NETSURF_FOLIO_SOURCE = netsurf-all-$(NETSURF_FOLIO_VERSION).tar.gz
NETSURF_FOLIO_SITE = https://download.netsurf-browser.org/netsurf/releases/source-full
NETSURF_FOLIO_LICENSE = GPL-2.0-only, MIT
NETSURF_FOLIO_LICENSE_FILES = netsurf/COPYING libnsfb/COPYING

NETSURF_FOLIO_DEPENDENCIES = \
	expat \
	freetype \
	jpeg \
	libcurl \
	libpng \
	openssl \
	webp \
	zlib \
	host-bison \
	host-flex \
	host-gperf \
	host-libpng \
	host-pkgconf \
	host-zlib

NETSURF_FOLIO_TMP_PREFIX = $(@D)/inst-framebuffer

NETSURF_FOLIO_TARGET_LIBS = \
	libnslog \
	libwapcaplet \
	libparserutils \
	libcss \
	libhubbub \
	libdom \
	libnsbmp \
	libnsgif \
	librosprite \
	libnsutils \
	libutf8proc \
	libnspsl \
	libsvgtiny \
	libnsfb

define NETSURF_FOLIO_COPY_SOURCES
	$(INSTALL) -D -m 0644 $(NETSURF_FOLIO_PKGDIR)/src/libnsfb_folio.h \
		$(@D)/libnsfb/include/libnsfb_folio.h
	$(INSTALL) -D -m 0644 $(NETSURF_FOLIO_PKGDIR)/src/folio_surface.c \
		$(@D)/libnsfb/src/surface/folio.c
	$(INSTALL) -D -m 0644 $(NETSURF_FOLIO_PKGDIR)/src/folio_sandbox.h \
		$(@D)/netsurf/frontends/framebuffer/folio_sandbox.h
	$(INSTALL) -D -m 0644 $(NETSURF_FOLIO_PKGDIR)/src/folio_sandbox.c \
		$(@D)/netsurf/frontends/framebuffer/folio_sandbox.c
endef
NETSURF_FOLIO_POST_PATCH_HOOKS += NETSURF_FOLIO_COPY_SOURCES

NETSURF_FOLIO_CONFIG = \
	TARGET=framebuffer \
	PREFIX=/usr \
	NETSURF_FB_FRONTEND=folio \
	NETSURF_FB_FONTLIB=freetype \
	NETSURF_FB_FONTPATH="/usr/share/fonts/atkinsonhyperlegiblenext:/usr/share/fonts/atkinsonhyperlegible:/usr/share/fonts/atkinsonhyperlegiblemono:/usr/share/fonts/liberation:/usr/share/fonts/opendyslexic" \
	NETSURF_FB_FONT_SANS_SERIF="AtkinsonHyperlegibleNext[wght].ttf" \
	NETSURF_FB_FONT_SANS_SERIF_BOLD="AtkinsonHyperlegible-Bold.ttf" \
	NETSURF_FB_FONT_SANS_SERIF_ITALIC="AtkinsonHyperlegibleNext-Italic[wght].ttf" \
	NETSURF_FB_FONT_SANS_SERIF_ITALIC_BOLD="AtkinsonHyperlegible-BoldItalic.ttf" \
	NETSURF_FB_FONT_SERIF="LiberationSerif-Regular.ttf" \
	NETSURF_FB_FONT_SERIF_BOLD="LiberationSerif-Bold.ttf" \
	NETSURF_FB_FONT_MONOSPACE="AtkinsonHyperlegibleMono[wght].ttf" \
	NETSURF_FB_FONT_MONOSPACE_BOLD="AtkinsonHyperlegibleMono[wght].ttf" \
	NETSURF_FB_FONT_CURSIVE="AtkinsonHyperlegibleNext-Italic[wght].ttf" \
	NETSURF_FB_FONT_FANTASY="AtkinsonHyperlegible-Bold.ttf" \
	NETSURF_USE_DUKTAPE=YES \
	NETSURF_USE_CURL=YES \
	NETSURF_USE_OPENSSL=YES \
	NETSURF_USE_WEBP=YES \
	NETSURF_USE_NSSVG=YES \
	NETSURF_USE_ROSPRITE=YES \
	NETSURF_USE_PNG=YES \
	NETSURF_USE_JPEG=YES \
	NETSURF_USE_JPEGXL=NO \
	NETSURF_USE_HARU_PDF=NO \
	NETSURF_USE_VIDEO=NO \
	NETSURF_USE_LIBICONV_PLUG=YES \
	NETSURF_STRIP_BINARY=NO

define NETSURF_FOLIO_BUILD_CMDS
	mkdir -p $(NETSURF_FOLIO_TMP_PREFIX)/include \
		$(NETSURF_FOLIO_TMP_PREFIX)/lib \
		$(NETSURF_FOLIO_TMP_PREFIX)/bin
	$(MAKE) -C $(@D)/buildsystem \
		PREFIX=$(NETSURF_FOLIO_TMP_PREFIX) DESTDIR= install
	$(HOST_MAKE_ENV) $(HOST_CONFIGURE_OPTS) $(MAKE) -C $(@D)/nsgenbind \
		HOST=$(GNU_HOST_NAME) BUILD=$(GNU_HOST_NAME) \
		PREFIX=$(NETSURF_FOLIO_TMP_PREFIX) \
		NSSHARED=$(@D)/buildsystem \
		WARNFLAGS='-Wall -W -Wno-error' \
		DESTDIR= install
	for lib in $(NETSURF_FOLIO_TARGET_LIBS); do \
		$(TARGET_MAKE_ENV) $(TARGET_CONFIGURE_OPTS) \
		$(MAKE) -C $(@D)/$$lib \
			HOST=$(GNU_TARGET_NAME) BUILD=$(GNU_HOST_NAME) \
			PREFIX=/usr \
			DESTDIR=$(STAGING_DIR) \
			NSSHARED=$(@D)/buildsystem \
			PKGCONFIG="$(PKG_CONFIG_HOST_BINARY)" \
			WITH_LIBXML_BINDING=no \
			WITH_EXPAT_BINDING=yes \
			WARNFLAGS='-Wall -W -Wno-error' \
			install || exit 1; \
	done
	$(TARGET_MAKE_ENV) $(TARGET_CONFIGURE_OPTS) \
		PATH="$(NETSURF_FOLIO_TMP_PREFIX)/bin:$(BR_PATH)" \
		$(MAKE) -C $(@D)/netsurf \
			HOST=Linux \
			CC="$(TARGET_CC)" \
			CXX="$(TARGET_CXX)" \
			AR="$(TARGET_AR)" \
			PKG_CONFIG="$(PKG_CONFIG_HOST_BINARY)" \
			BUILD_CC="$(HOSTCC)" \
			BUILD_CFLAGS="$(HOST_CFLAGS)" \
			BUILD_LDFLAGS="$(HOST_LDFLAGS) -Wl,-rpath,$(HOST_DIR)/lib" \
			BUILD_LIBPNG_CFLAGS="$$(PKG_CONFIG_LIBDIR=$(HOST_DIR)/lib/pkgconfig PKG_CONFIG_SYSROOT_DIR=/ $(PKG_CONFIG_HOST_BINARY) --cflags libpng)" \
			BUILD_LIBPNG_LDFLAGS="$$(PKG_CONFIG_LIBDIR=$(HOST_DIR)/lib/pkgconfig PKG_CONFIG_SYSROOT_DIR=/ $(PKG_CONFIG_HOST_BINARY) --libs libpng)" \
			$(NETSURF_FOLIO_CONFIG)
endef

define NETSURF_FOLIO_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/netsurf/nsfb \
		$(TARGET_DIR)/usr/lib/folio/netsurf-folio
	$(INSTALL) -d $(TARGET_DIR)/usr/share/netsurf
	for f in adblock.css credits.html default.css internal.css licence.html \
		netsurf.png quirks.css welcome.html; do \
		$(INSTALL) -m 0644 $(@D)/netsurf/frontends/framebuffer/res/$$f \
			$(TARGET_DIR)/usr/share/netsurf/$$f || exit 1; \
	done
	$(INSTALL) -m 0644 $(@D)/netsurf/frontends/framebuffer/res/en/Messages \
		$(TARGET_DIR)/usr/share/netsurf/Messages
endef

$(eval $(generic-package))
