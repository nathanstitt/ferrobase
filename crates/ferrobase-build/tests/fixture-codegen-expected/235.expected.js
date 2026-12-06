import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { DirectEventHandler, Float, Int32, WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type DrawerStateEvent = Readonly<{
  drawerState: Int32
}>;
type DrawerSlideEvent = Readonly<{
  offset: Float
}>;
type AndroidDrawerLayoutNativeProps = Readonly<{
  ...ViewProps,
  keyboardDismissMode?: WithDefault<'none' | 'on-drag', 'none'>,
  drawerBackgroundColor: ColorValue,
  drawerPosition?: WithDefault<'left' | 'right', 'left'>,
  drawerWidth?: WithDefault<Float, null>,
  drawerLockMode?: WithDefault<'unlocked' | 'locked-closed' | 'locked-open', 'unlocked'>,
  onDrawerSlide?: ?DirectEventHandler<DrawerSlideEvent>,
  onDrawerStateChanged?: ?DirectEventHandler<DrawerStateEvent>,
  onDrawerOpen?: ?DirectEventHandler<null>,
  onDrawerClose?: ?DirectEventHandler<null>,
  statusBarBackgroundColor?: ?ColorValue,
}>;
type NativeType = HostComponent<AndroidDrawerLayoutNativeProps>;
interface NativeCommands {
  -openDrawer: (viewRef: React.ElementRef<NativeType>) => void,
  -closeDrawer: (viewRef: React.ElementRef<NativeType>) => void,
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'AndroidDrawerLayout';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "AndroidDrawerLayout",
  directEventTypes: {
    topDrawerSlide: {
      registrationName: "onDrawerSlide"
    },
    topDrawerStateChanged: {
      registrationName: "onDrawerStateChanged"
    },
    topDrawerOpen: {
      registrationName: "onDrawerOpen"
    },
    topDrawerClose: {
      registrationName: "onDrawerClose"
    }
  },
  validAttributes: {
    keyboardDismissMode: true,
    drawerBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    drawerPosition: true,
    drawerWidth: true,
    drawerLockMode: true,
    statusBarBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    ...ConditionallyIgnoredEventHandlers({
      onDrawerSlide: true,
      onDrawerStateChanged: true,
      onDrawerOpen: true,
      onDrawerClose: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  openDrawer(ref) {
    dispatchCommand(ref, "openDrawer", []);
  },
  closeDrawer(ref) {
    dispatchCommand(ref, "closeDrawer", []);
  }
};
