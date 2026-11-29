# Switching to Web after loading native images

The recording starts with the permitted map already painted in the native reader. Pressing `w` starts a delayed Web fetch with the previously cached blocked raster still in the cache. The native map stays visible during that window and the permission banner shows loading with Revoke. The Web raster takes over with the map present.

The dark Tokyo Night and light Catppuccin Latte windows are 1280×900. The narrow Tokyo Night window is 490×900. The animation clock is slowed 5×. In all three, the map stays visible through every recorded frame and its top edge moves by 1 px between the settled renderers.

The two fixture requests come from the initial consented native download and the consented Web download. The capture uses the isolated demo network.
