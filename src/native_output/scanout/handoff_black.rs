//! Independent, fully initialized public black BO for the greeter handoff.
use super::*;
use oblivion_one::native::kms::DrmFormatModifierPair;
use std::os::fd::OwnedFd;
pub(crate) enum HandoffBlackBuffer{
    Dumb(DumbFramebuffer),
    Gbm(GbmBlack),
}
pub(crate) struct GbmBlack{
    _bo:gbm::BufferObject<()>,
    _device:gbm::Device<OwnedFd>,
    fd:RawFd,
    fb:u32,
    cleanup:bool,
}
impl GbmBlack{
    fn create(kms:&fs::File,width:u32,height:u32,pair:DrmFormatModifierPair)->io::Result<Self>{
        let alpha=super::dumb::opaque_handoff_black(pair.fourcc).ok_or_else(||io::Error::other("unsupported GBM handoff format"))?;
        let device=gbm::Device::new(duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?)?;
        let format=gbm::Format::try_from(pair.fourcc).map_err(|_|io::Error::other("invalid GBM FourCC"))?;
        let mut bo=device.create_buffer_object_with_modifiers2::<()>(width,height,format,
            std::iter::once(gbm::Modifier::from(pair.modifier)),
            gbm::BufferObjectFlags::SCANOUT|gbm::BufferObjectFlags::RENDERING)?;
        if bo.plane_count()!=1||u64::from(bo.modifier())!=pair.modifier{
            return Err(io::Error::other("handoff BO layout not CPU-clearable"));
        }
        // A successful GBM CPU map/unmap is the initialization proof.
        // Never add or present an uncleared buffer.
        bo.map_mut(0,0,width,height,|mapping|{
            if mapping.stride()<width.saturating_mul(4){return Err(io::Error::other("invalid GBM mapped stride"));}
            let bytes=mapping.buffer_mut();
            bytes.fill(0);
            if alpha!=0{for pixel in bytes.chunks_exact_mut(4){pixel.copy_from_slice(&alpha.to_le_bytes());}}
            Ok(())
        })??;
        let fb=super::gbm_cpu::add_gbm_framebuffer(kms.as_fd(),&bo)?;
        Ok(Self{_bo:bo,_device:device,fd:kms.as_raw_fd(),fb,cleanup:true})
    }
}
impl Drop for GbmBlack{
    fn drop(&mut self){
        if self.cleanup{let _=drm_ffi::mode::rm_fb(unsafe{BorrowedFd::borrow_raw(self.fd)},self.fb);}
        crate::gpu_residency::record_gpu_resource_retirement(crate::gpu_residency::GpuResourceClass::DrmFramebuffer,None);
    }
}
impl HandoffBlackBuffer{
    pub(crate) fn create(kms:&fs::File,width:u32,height:u32,fourcc:u32,pair:Option<DrmFormatModifierPair>)->io::Result<Self>{
        if let Some(pair)=pair{
            match GbmBlack::create(kms,width,height,pair){
                Ok(black)=>return Ok(Self::Gbm(black)),
                Err(error)=>eprintln!("astrea-handoff GBM map/allocation rejected, trying linear: {error}"),
            }
        }
        DumbFramebuffer::create_handoff_black(kms,width,height,fourcc).map(Self::Dumb)
    }
    pub(crate) fn framebuffer(&self)->u32{match self{Self::Dumb(b)=>b.fb_id,Self::Gbm(b)=>b.fb}}
    pub(crate) fn close_preserving_scanout(&mut self)->io::Result<()>{
        match self{
            Self::Dumb(b)=>b.close_preserving_scanout(),
            Self::Gbm(b)=>{
                super::dumb::close_framebuffer_preserving_scanout(b.fd,b.fb)?;
                b.cleanup=false;
                Ok(())
            }
        }
    }
}
