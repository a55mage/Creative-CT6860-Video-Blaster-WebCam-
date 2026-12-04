"""Driver in spazio utente per la Creative Video Blaster WebCam Go (CT6860)."""
from .camera import (Camera, CamError, CamNotFound, DownloadResult, Photo,
                     check_jpeg, fix_jpeg, not_found_help)

__version__ = "0.1.0"
__all__ = ["Camera", "CamError", "CamNotFound", "DownloadResult", "Photo",
           "check_jpeg", "fix_jpeg", "not_found_help"]
