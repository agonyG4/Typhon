// Isolated qualification: no DRM master, modeset, or active framebuffer writes.
// Build: cc -O2 -Wall -Wextra tools/perf/typhon-vulkan-cursor-probe.c -o
// /tmp/typhon-vulkan-cursor-probe -lvulkan -lgbm Run: timeout 15s
// /tmp/typhon-vulkan-cursor-probe /dev/dri/renderD128 CPU readback is
// diagnostic only; the tested transfer itself stays on GPU.
#include <fcntl.h>
#include <gbm.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
#include <vulkan/vulkan.h>
#define CHECK(x)                                                               \
  do {                                                                         \
    VkResult r = (x);                                                          \
    if (r != VK_SUCCESS) {                                                     \
      fprintf(stderr, "%s: %d\n", #x, r);                                      \
      return 2;                                                                \
    }                                                                          \
  } while (0)
int main(int argc, char **argv) {
  const char *node = argc > 1 ? argv[1] : "/dev/dri/renderD128";
  struct stat st;
  if (stat(node, &st) || !S_ISCHR(st.st_mode)) {
    perror("render node");
    return 2;
  }

  VkInstance inst;
  VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                           .apiVersion = VK_API_VERSION_1_2};
  VkInstanceCreateInfo ic = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                             .pApplicationInfo = &app};
  CHECK(vkCreateInstance(&ic, 0, &inst));
  uint32_t n = 0;
  CHECK(vkEnumeratePhysicalDevices(inst, &n, 0));
  VkPhysicalDevice ps[16];
  if (n > 16)
    return 2;
  CHECK(vkEnumeratePhysicalDevices(inst, &n, ps));
  VkPhysicalDevice p = VK_NULL_HANDLE;
  for (unsigned i = 0; i < n; i++) {
    VkPhysicalDeviceDrmPropertiesEXT drm = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
    VkPhysicalDeviceProperties2 props = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drm};
    vkGetPhysicalDeviceProperties2(ps[i], &props);
    if (drm.hasRender && drm.renderMajor == major(st.st_rdev) &&
        drm.renderMinor == minor(st.st_rdev)) {
      p = ps[i];
      printf("GPU %s\n", props.properties.deviceName);
      break;
    }
  }
  if (!p) {
    puts("No Vulkan device matches render node");
    return 2;
  }
  VkDrmFormatModifierPropertiesListEXT list = {
      .sType = VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT};
  VkFormatProperties2 fp = {.sType = VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
                            .pNext = &list};
  vkGetPhysicalDeviceFormatProperties2(p, VK_FORMAT_B8G8R8A8_UNORM, &fp);
  list.pDrmFormatModifierProperties = calloc(
      list.drmFormatModifierCount, sizeof(*list.pDrmFormatModifierProperties));
  vkGetPhysicalDeviceFormatProperties2(p, VK_FORMAT_B8G8R8A8_UNORM, &fp);
  int linear = 0;
  for (unsigned i = 0; i < list.drmFormatModifierCount; i++) {
    VkDrmFormatModifierPropertiesEXT m = list.pDrmFormatModifierProperties[i];
    if (m.drmFormatModifier == 0) {
      linear = 1;
      printf("LINEAR modifier: features=%#x planes=%u transfer_dst=%d "
             "transfer_src=%d\n",
             m.drmFormatModifierTilingFeatures, m.drmFormatModifierPlaneCount,
             !!(m.drmFormatModifierTilingFeatures &
                VK_FORMAT_FEATURE_TRANSFER_DST_BIT),
             !!(m.drmFormatModifierTilingFeatures &
                VK_FORMAT_FEATURE_TRANSFER_SRC_BIT));
    }
  }
  free(list.pDrmFormatModifierProperties);
  if (!linear) {
    puts("No explicit linear modifier");
    return 3;
  }
  VkPhysicalDeviceExternalImageFormatInfo ext = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
      .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
  VkPhysicalDeviceImageDrmFormatModifierInfoEXT mi = {
      .sType =
          VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
      .pNext = &ext,
      .drmFormatModifier = 0,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
  VkPhysicalDeviceImageFormatInfo2 fi = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
      .pNext = &mi,
      .format = VK_FORMAT_B8G8R8A8_UNORM,
      .type = VK_IMAGE_TYPE_2D,
      .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
      .usage =
          VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
  VkExternalImageFormatProperties ei = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
  VkImageFormatProperties2 ip = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, .pNext = &ei};
  VkResult r = vkGetPhysicalDeviceImageFormatProperties2(p, &fi, &ip);
  printf("DMA_BUF transfer src+dst query: %d external flags=%#x\n", r,
         ei.externalMemoryProperties.externalMemoryFeatures);
  if (r != VK_SUCCESS || !(ei.externalMemoryProperties.externalMemoryFeatures &
                           VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT))
    return 3;
  uint32_t qn = 0;
  vkGetPhysicalDeviceQueueFamilyProperties(p, &qn, 0);
  VkQueueFamilyProperties *qs = calloc(qn, sizeof(*qs));
  vkGetPhysicalDeviceQueueFamilyProperties(p, &qn, qs);
  uint32_t q = 0;
  while (q < qn && !(qs[q].queueFlags & VK_QUEUE_GRAPHICS_BIT))
    q++;
  free(qs);
  if (q == qn)
    return 2;
  float pr = 1;
  VkDeviceQueueCreateInfo qi = {.sType =
                                    VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                .queueFamilyIndex = q,
                                .queueCount = 1,
                                .pQueuePriorities = &pr};
  const char *extensions[] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
                              VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
                              VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME,
                              VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME,
                              VK_EXT_QUEUE_FAMILY_FOREIGN_EXTENSION_NAME};
  VkDeviceCreateInfo di = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                           .queueCreateInfoCount = 1,
                           .pQueueCreateInfos = &qi,
                           .enabledExtensionCount = 5,
                           .ppEnabledExtensionNames = extensions};
  VkDevice dev;
  CHECK(vkCreateDevice(p, &di, 0, &dev));
  VkQueue queue;
  vkGetDeviceQueue(dev, q, 0, &queue);
  int fd = open(node, O_RDWR | O_CLOEXEC);
  if (fd < 0) {
    perror("open");
    return 2;
  }
  struct gbm_device *g = gbm_create_device(fd);
  uint64_t modifier = 0;
  struct gbm_bo *bo = gbm_bo_create_with_modifiers2(
      g, 64, 64, GBM_FORMAT_ARGB8888, &modifier, 1, GBM_BO_USE_SCANOUT);
  if (!bo) {
    perror("GBM");
    return 2;
  }
  if (gbm_bo_get_modifier(bo) != 0 || gbm_bo_get_plane_count(bo) != 1) {
    puts("Unexpected GBM layout");
    return 3;
  }
  int prime = gbm_bo_get_fd_for_plane(bo, 0);
  if (prime < 0)
    return 2;
  off_t bytes = lseek(prime, 0, SEEK_END);
  if (bytes <= 0)
    return 2;
  if (lseek(prime, 0, SEEK_SET) < 0)
    return 2;
  VkSubresourceLayout layout = {.offset = gbm_bo_get_offset(bo, 0),
                                .rowPitch = gbm_bo_get_stride_for_plane(bo, 0)};
  printf("GBM LINEAR fd offset=%lu pitch=%lu size=%ld\n",
         (unsigned long)layout.offset, (unsigned long)layout.rowPitch,
         (long)bytes);
  VkExternalMemoryImageCreateInfo em = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
  VkImageDrmFormatModifierExplicitCreateInfoEXT ex = {
      .sType =
          VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
      .pNext = &em,
      .drmFormatModifier = 0,
      .drmFormatModifierPlaneCount = 1,
      .pPlaneLayouts = &layout};
  VkImageCreateInfo im = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                          .pNext = &ex,
                          .imageType = VK_IMAGE_TYPE_2D,
                          .format = fi.format,
                          .extent = {64, 64, 1},
                          .mipLevels = 1,
                          .arrayLayers = 1,
                          .samples = VK_SAMPLE_COUNT_1_BIT,
                          .tiling = fi.tiling,
                          .usage = fi.usage,
                          .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
                          .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED};
  VkImage dst;
  CHECK(vkCreateImage(dev, &im, 0, &dst));
  VkMemoryRequirements mr;
  vkGetImageMemoryRequirements(dev, dst, &mr);
  PFN_vkGetMemoryFdPropertiesKHR fdprops =
      (PFN_vkGetMemoryFdPropertiesKHR)vkGetDeviceProcAddr(
          dev, "vkGetMemoryFdPropertiesKHR");
  if (!fdprops)
    return 2;
  VkMemoryFdPropertiesKHR fdp = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR};
  CHECK(fdprops(dev, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, prime,
                &fdp));
  uint32_t bits = mr.memoryTypeBits & fdp.memoryTypeBits;
  printf("memory requirements size=%lu bits=%#x fd_bits=%#x\n",
         (unsigned long)mr.size, mr.memoryTypeBits, fdp.memoryTypeBits);
  if (!bits || (uint64_t)bytes < mr.size)
    return 3;
  VkMemoryDedicatedAllocateInfo dedicated = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .image = dst};
  VkImportMemoryFdInfoKHR import = {
      .sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
      .pNext = &dedicated,
      .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
      .fd = prime};
  VkMemoryAllocateInfo ma = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                             .pNext = &import,
                             .allocationSize = (VkDeviceSize)bytes,
                             .memoryTypeIndex = __builtin_ctz(bits)};
  VkDeviceMemory dm;
  CHECK(vkAllocateMemory(dev, &ma, 0, &dm));
  CHECK(vkBindImageMemory(dev, dst, dm, 0));
  puts("DMA_BUF bound as Vulkan transfer destination");
  // Renderable optimal image -> imported LINEAR image -> CPU-visible
  // verification buffer.
  im.pNext = 0;
  im.tiling = VK_IMAGE_TILING_OPTIMAL;
  im.usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
  VkImage src;
  CHECK(vkCreateImage(dev, &im, 0, &src));
  vkGetImageMemoryRequirements(dev, src, &mr);
  ma.pNext = 0;
  ma.allocationSize = mr.size;
  ma.memoryTypeIndex = __builtin_ctz(mr.memoryTypeBits);
  VkDeviceMemory sm;
  CHECK(vkAllocateMemory(dev, &ma, 0, &sm));
  CHECK(vkBindImageMemory(dev, src, sm, 0));
  VkBufferCreateInfo bi = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                           .size = 64 * 64 * 4,
                           .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                           .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
  VkBuffer buf;
  CHECK(vkCreateBuffer(dev, &bi, 0, &buf));
  vkGetBufferMemoryRequirements(dev, buf, &mr);
  VkPhysicalDeviceMemoryProperties mem;
  vkGetPhysicalDeviceMemoryProperties(p, &mem);
  unsigned idx = 0;
  while (idx < mem.memoryTypeCount &&
         (!(mr.memoryTypeBits & (1u << idx)) ||
          ((mem.memoryTypes[idx].propertyFlags &
            (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
             VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) !=
           (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
            VK_MEMORY_PROPERTY_HOST_COHERENT_BIT))))
    idx++;
  if (idx == mem.memoryTypeCount)
    return 2;
  ma.allocationSize = mr.size;
  ma.memoryTypeIndex = idx;
  VkDeviceMemory bm;
  CHECK(vkAllocateMemory(dev, &ma, 0, &bm));
  CHECK(vkBindBufferMemory(dev, buf, bm, 0));
  VkCommandPoolCreateInfo pi = {.sType =
                                    VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                .queueFamilyIndex = q};
  VkCommandPool pool;
  CHECK(vkCreateCommandPool(dev, &pi, 0, &pool));
  VkCommandBufferAllocateInfo ca = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = pool,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1};
  VkCommandBuffer cmd;
  CHECK(vkAllocateCommandBuffers(dev, &ca, &cmd));
  VkCommandBufferBeginInfo cb = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
  CHECK(vkBeginCommandBuffer(cmd, &cb));
  VkImageSubresourceRange range = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
  VkImageMemoryBarrier barriers[2] = {
      {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
       .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
       .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
       .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
       .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
       .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
       .image = src,
       .subresourceRange = range},
      {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
       .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
       .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
       .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
       .srcQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT,
       .dstQueueFamilyIndex = q,
       .image = dst,
       .subresourceRange = range}};
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                       VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, 0, 0, 0, 2,
                       barriers);
  VkClearColorValue color = {.float32 = {0.25f, 0.5f, 0.75f, 1.0f}};
  vkCmdClearColorImage(cmd, src, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &color,
                       1, &range);
  VkImageMemoryBarrier b = barriers[0];
  b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
  b.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
  b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
  b.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                       VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, 0, 0, 0, 1, &b);
  VkImageCopy cp = {.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                    .dstSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                    .extent = {64, 64, 1}};
  vkCmdCopyImage(cmd, src, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, dst,
                 VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &cp);
  b.image = dst;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                       VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, 0, 0, 0, 1, &b);
  VkBufferImageCopy bc = {
      .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
      .imageExtent = {64, 64, 1}};
  vkCmdCopyImageToBuffer(cmd, dst, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf, 1,
                         &bc);
  VkMemoryBarrier mb = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                        .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                        .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                       VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, 0, 0, 0);
  // Release the imported image back to the foreign (DRM) domain.
  b.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
  b.dstAccessMask = 0;
  b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
  b.newLayout = VK_IMAGE_LAYOUT_GENERAL;
  b.srcQueueFamilyIndex = q;
  b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                       VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, 0, 0, 0, 1,
                       &b);
  CHECK(vkEndCommandBuffer(cmd));
  VkExportSemaphoreCreateInfo se = {
      .sType = VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
      .handleTypes = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT};
  VkSemaphoreCreateInfo sci = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
                               .pNext = &se};
  VkSemaphore sem;
  CHECK(vkCreateSemaphore(dev, &sci, 0, &sem));
  VkFenceCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  VkFence fence;
  CHECK(vkCreateFence(dev, &fci, 0, &fence));
  VkSubmitInfo sub = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                      .commandBufferCount = 1,
                      .pCommandBuffers = &cmd,
                      .signalSemaphoreCount = 1,
                      .pSignalSemaphores = &sem};
  CHECK(vkQueueSubmit(queue, 1, &sub, fence));
  PFN_vkGetSemaphoreFdKHR getfd =
      (PFN_vkGetSemaphoreFdKHR)vkGetDeviceProcAddr(dev, "vkGetSemaphoreFdKHR");
  if (!getfd)
    return 2;
  VkSemaphoreGetFdInfoKHR info = {
      .sType = VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR,
      .semaphore = sem,
      .handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT};
  int sync_fd = -1;
  CHECK(getfd(dev, &info, &sync_fd));
  if (sync_fd >= 0) {
    struct pollfd ready = {.fd = sync_fd, .events = POLLIN};
    int polled = poll(&ready, 1, 5000);
    close(sync_fd);
    if (polled != 1 || !(ready.revents & POLLIN) ||
        (ready.revents & (POLLERR | POLLHUP | POLLNVAL))) {
      puts("Invalid completion sync_file");
      return 4;
    }
    puts("completion sync_file signaled");
  } else {
    puts("completion already signaled (sync fd -1)");
  }
  CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 5000000000ULL));
  vkDestroyFence(dev, fence, 0);
  vkDestroySemaphore(dev, sem, 0);
  unsigned char *pixels;
  CHECK(vkMapMemory(dev, bm, 0, VK_WHOLE_SIZE, 0, (void **)&pixels));
  printf("readback BGRA=%u,%u,%u,%u\n", pixels[0], pixels[1], pixels[2],
         pixels[3]);
  int ok = 1;
  for (unsigned i = 0; i < 64 * 64; i++) {
    unsigned char *v = pixels + i * 4;
    if (v[0] < 190 || v[0] > 192 || v[1] < 127 || v[1] > 129 || v[2] < 63 ||
        v[2] > 65 || v[3] != 255) {
      ok = 0;
      break;
    }
  }
  vkUnmapMemory(dev, bm);
  printf("pixel verification %s\n", ok ? "PASS" : "FAIL");
  vkDestroyCommandPool(dev, pool, 0);
  vkDestroyBuffer(dev, buf, 0);
  vkFreeMemory(dev, bm, 0);
  vkDestroyImage(dev, src, 0);
  vkFreeMemory(dev, sm, 0);
  vkDestroyImage(dev, dst, 0);
  vkFreeMemory(dev, dm, 0);
  vkDestroyDevice(dev, 0);
  gbm_bo_destroy(bo);
  gbm_device_destroy(g);
  close(fd);
  vkDestroyInstance(inst, 0);
  return ok ? 0 : 4;
}
