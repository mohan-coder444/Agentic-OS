import { combineReducers, configureStore } from "@reduxjs/toolkit";
import { useMemo } from "react";
import { useSelector } from "react-redux";
import userReducer, { clearUserData, setUserData } from "./slices/userSlice.js";
import chatReducer from "./slices/chatSlice.js";
import builderReducer from "./slices/builderSlice.js";

const reduce = combineReducers({ user: userReducer, chat: chatReducer, builder: builderReducer });

export const store = configureStore({
  reducer(state, action) {
    const switched = setUserData.match(action) && state?.user.userData?._id !== action.payload?._id;
    return reduce(switched || clearUserData.match(action) ? undefined : state, action);
  },
});

// An old request can still finish after the workspace has unmounted.
export function dispatchForOwner(owner) {
  return (action) => {
    if (owner && store.getState().user.userData?._id === owner) return store.dispatch(action);
  };
}

export function useWorkspaceDispatch() {
  const owner = useSelector((state) => state.user.userData?._id);
  return useMemo(() => dispatchForOwner(owner), [owner]);
}
